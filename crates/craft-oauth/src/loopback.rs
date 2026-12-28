//! The loopback redirect listener (RFC 8252 sections 7.3 and 8.3).

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::net::Ipv4Addr;

use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{AbortHandle, JoinSet};
use zeroize::Zeroizing;

use crate::error::{Error, Field};
use crate::flow::AuthorizationFlow;
use crate::redirect::{MAX_REQUEST_HEAD, parse_callback};
use crate::secret::AuthorizationCode;

/// The most connections the listener reads at once. When another one arrives, the oldest one
/// still being read is closed, so connections that send nothing cannot hold up the redirect.
pub const MAX_CONNECTIONS: usize = 8;

/// The longest listener path accepted, in bytes.
const MAX_PATH: usize = 256;

/// The pages the listener answers the browser with: one when the sign-in can go on in the app,
/// one when the redirect is refused. Each is an HTML document the caller writes, in the user's
/// language. The listener does not wait on a browser that reads slowly: it writes as much of the
/// answer as the connection takes at once and closes the connection, so a page should stay within
/// a few KiB.
#[derive(Debug, Clone)]
pub struct Pages {
    success: String,
    failure: String,
}

impl Pages {
    /// The success and failure pages.
    pub fn new(success: impl Into<String>, failure: impl Into<String>) -> Self {
        Self { success: success.into(), failure: failure.into() }
    }
}

/// A listener for one redirect, on `127.0.0.1` and a port the operating system picks.
///
/// It binds the IPv4 loopback address only, never a wildcard address, so no other machine can
/// reach it, and its redirect URI uses the address rather than `localhost`, as RFC 8252 section
/// 8.3 recommends. It closes when [`LoopbackListener::wait`] returns or the listener is dropped.
pub struct LoopbackListener {
    listener: TcpListener,
    path: String,
    redirect_uri: String,
}

impl LoopbackListener {
    /// Binds a new listener whose redirect URI ends in `path`, such as `/callback`.
    ///
    /// The path is `/`, or segments of letters, digits, `-`, `.`, `_` and `~` each after a `/`,
    /// none of them `.` or `..`, so a browser sends it back exactly as written.
    pub async fn bind(path: &str) -> Result<Self, Error> {
        if !is_canonical_path(path) {
            return Err(Error::Invalid(Field::Path));
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.map_err(|error| Error::Io(error.kind()))?;
        let port = listener.local_addr().map_err(|error| Error::Io(error.kind()))?.port();
        Ok(Self { listener, path: path.to_owned(), redirect_uri: format!("http://127.0.0.1:{port}{path}") })
    }

    /// The redirect URI to start the flow with.
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// Waits for the redirect that belongs to `flow`, answers it with one of `pages`, and closes.
    ///
    /// A request for another path gets `404`. A request that is not a well-formed `GET`, or whose
    /// `state` is missing or not the flow's, gets `400` with the failure page, and the listener
    /// goes on waiting, so another local process cannot end the sign-in by guessing. The redirect
    /// whose `state` matches ends the wait: with its code and the success page, or, when it carries
    /// an `error` or no usable code, with that error and the failure page.
    ///
    /// The future does not end on its own while no matching redirect arrives; drop it to cancel
    /// the sign-in, which closes the listener and every connection.
    pub async fn wait(self, flow: &AuthorizationFlow, pages: &Pages) -> Result<AuthorizationCode, Error> {
        if flow.redirect_uri() != self.redirect_uri {
            return Err(Error::RedirectMismatch);
        }
        let mut reads = JoinSet::new();
        let mut open: VecDeque<AbortHandle> = VecDeque::with_capacity(MAX_CONNECTIONS);
        loop {
            tokio::select! {
                // Aborted and finished reads keep their connection until they are joined. With more
                // of them than `open` holds, at least one has been aborted, so a join is due.
                accepted = self.listener.accept(), if reads.len() <= MAX_CONNECTIONS => {
                    let stream = match accepted {
                        Ok((stream, _)) => stream,
                        Err(error) if is_per_connection(error.kind()) => continue,
                        Err(error) => return Err(Error::Io(error.kind())),
                    };
                    if open.len() >= MAX_CONNECTIONS
                        && let Some(oldest) = open.pop_front()
                    {
                        oldest.abort();
                    }
                    open.push_back(reads.spawn(read_head(stream)));
                }
                Some(done) = reads.join_next_with_id() => {
                    let (id, (stream, head)) = match done {
                        Ok(done) => done,
                        Err(error) => {
                            open.retain(|handle| handle.id() != error.id());
                            continue;
                        }
                    };
                    open.retain(|handle| handle.id() != id);
                    let Some(head) = head else { continue };
                    let callback = match parse_callback(&head, &self.path) {
                        Ok(Some(callback)) => callback,
                        Ok(None) => {
                            reply(&stream, "404 Not Found", "");
                            continue;
                        }
                        Err(_) => {
                            reply(&stream, "400 Bad Request", &pages.failure);
                            continue;
                        }
                    };
                    match flow.accept(callback) {
                        Ok(code) => {
                            reply(&stream, "200 OK", &pages.success);
                            return Ok(code);
                        }
                        Err(Error::MissingState | Error::StateMismatch) => reply(&stream, "400 Bad Request", &pages.failure),
                        Err(error) => {
                            reply(&stream, "400 Bad Request", &pages.failure);
                            return Err(error);
                        }
                    }
                }
            }
        }
    }
}

/// A path that a browser does not rewrite: `/`, or non-empty segments of unreserved characters
/// (RFC 3986 section 2.3) that are not `.` or `..`.
pub(crate) fn is_canonical_path(path: &str) -> bool {
    let unreserved = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
    let Some(rest) = path.strip_prefix('/') else { return false };
    path.len() <= MAX_PATH
        && (rest.is_empty()
            || rest.split('/').all(|segment| !segment.is_empty() && segment != "." && segment != ".." && segment.bytes().all(unreserved)))
}

/// Accept errors that concern one connection only, after which the listener can go on.
fn is_per_connection(kind: ErrorKind) -> bool {
    matches!(kind, ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::Interrupted)
}

/// Reads a request head, up to the blank line that ends it. Gives `None` for a connection that
/// closes first; a head longer than [`MAX_REQUEST_HEAD`] comes back whole, for
/// [`parse_callback`] to refuse.
async fn read_head(mut stream: TcpStream) -> (TcpStream, Option<Zeroizing<Vec<u8>>>) {
    // One more byte than the longest head, so an overlong head is seen as one.
    let mut buffer = Zeroizing::new(vec![0u8; MAX_REQUEST_HEAD + 1]);
    let mut filled = 0;
    loop {
        let read = match stream.read(&mut buffer[filled..]).await {
            Ok(0) | Err(_) => return (stream, None),
            Ok(read) => read,
        };
        let start = filled.saturating_sub(3);
        filled += read;
        if filled == buffer.len() || buffer[start..filled].windows(4).any(|window| window == b"\r\n\r\n") {
            buffer.truncate(filled);
            return (stream, Some(buffer));
        }
    }
}

/// Writes a response without waiting: as much of it as the connection takes at once, which on a
/// new loopback connection is the whole of a page of a few KiB. The connection closes when the
/// caller drops it. Write errors are ignored: the browser may have gone, and the sign-in does not
/// depend on the page.
fn reply(stream: &TcpStream, status: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut rest = response.as_bytes();
    while !rest.is_empty() {
        match stream.try_write(rest) {
            Ok(0) | Err(_) => return,
            Ok(written) => rest = rest.get(written..).unwrap_or_default(),
        }
    }
}
