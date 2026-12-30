//! The loopback redirect listener (RFC 8252 sections 7.3 and 8.3).

use std::collections::VecDeque;
use std::future::poll_fn;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpStream as StdTcpStream};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use zeroize::Zeroizing;

use crate::error::{Error, Field};
use crate::flow::AuthorizationFlow;
use crate::redirect::{MAX_REQUEST_HEAD, parse_callback};
use crate::secret::AuthorizationCode;

/// The most connections the listener reads at once. When another one arrives, the listener
/// consumes any header already available from the oldest connection before closing it.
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
        let mut reads = VecDeque::with_capacity(MAX_CONNECTIONS);
        loop {
            let completed = tokio::select! {
                biased;
                completed = poll_fn(|context| poll_reads(&mut reads, context)) => completed,
                accepted = self.listener.accept() => {
                    let stream = match accepted {
                        Ok((stream, _)) => stream,
                        Err(error) if is_per_connection(error.kind()) => continue,
                        Err(error) => return Err(Error::Io(error.kind())),
                    };
                    let oldest = if reads.len() == MAX_CONNECTIONS { reads.pop_front() } else { None };
                    reads.push_back(PendingRead::new(stream));
                    debug_assert!(reads.len() <= MAX_CONNECTIONS);
                    oldest.and_then(PendingRead::finish_available)
                }
            };
            let Some((stream, head)) = completed else { continue };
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

type RequestHead = (StdTcpStream, Zeroizing<Vec<u8>>);

struct PendingRead {
    stream: TcpStream,
    buffer: Zeroizing<Vec<u8>>,
    filled: usize,
}

impl PendingRead {
    fn new(stream: TcpStream) -> Self {
        // One more byte than the longest head, so an overlong head is seen as one.
        Self { stream, buffer: Zeroizing::new(vec![0; MAX_REQUEST_HEAD + 1]), filled: 0 }
    }

    fn poll(&mut self, context: &mut Context<'_>) -> Poll<bool> {
        loop {
            let mut input = ReadBuf::new(&mut self.buffer[self.filled..]);
            if ready!(Pin::new(&mut self.stream).poll_read(context, &mut input)).is_err() || input.filled().is_empty() {
                return Poll::Ready(false);
            }
            let read = input.filled().len();
            if head_is_complete(&self.buffer, &mut self.filled, read) {
                return Poll::Ready(true);
            }
        }
    }

    fn completed(self) -> Option<RequestHead> {
        let stream = self.stream.into_std().ok()?;
        let mut buffer = self.buffer;
        buffer.truncate(self.filled);
        Some((stream, buffer))
    }

    /// At capacity, service bytes already in the oldest socket before discarding it. This
    /// final nonblocking read does not depend on Tokio having dispatched a readiness event.
    fn finish_available(self) -> Option<RequestHead> {
        let Self { stream, mut buffer, mut filled } = self;
        let stream = stream.into_std().ok()?;
        while let Ok(read) = (&stream).read(&mut buffer[filled..]) {
            if read == 0 {
                break;
            }
            if head_is_complete(&buffer, &mut filled, read) {
                buffer.truncate(filled);
                return Some((stream, buffer));
            }
        }
        None
    }
}

fn poll_reads(reads: &mut VecDeque<PendingRead>, context: &mut Context<'_>) -> Poll<Option<RequestHead>> {
    let completed = reads.iter_mut().enumerate().find_map(|(index, read)| match read.poll(context) {
        Poll::Ready(complete) => Some((index, complete)),
        Poll::Pending => None,
    });
    let Some((index, complete)) = completed else { return Poll::Pending };
    Poll::Ready(reads.remove(index).filter(|_| complete).and_then(PendingRead::completed))
}

/// A complete header ends in a blank line. Pass an overlong header to the parser for rejection.
fn head_is_complete(buffer: &[u8], filled: &mut usize, read: usize) -> bool {
    let start = filled.saturating_sub(3);
    *filled += read;
    *filled == buffer.len() || buffer[start..*filled].windows(4).any(|window| window == b"\r\n\r\n")
}

/// Writes a response without waiting: as much of it as the connection takes at once, which on a
/// new loopback connection is the whole of a page of a few KiB. The connection closes when the
/// caller drops it. Write errors are ignored: the browser may have gone, and the sign-in does not
/// depend on the page.
fn reply(mut stream: &StdTcpStream, status: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut rest = response.as_bytes();
    while !rest.is_empty() {
        match stream.write(rest) {
            Ok(0) | Err(_) => return,
            Ok(written) => rest = rest.get(written..).unwrap_or_default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncWriteExt;

    use super::*;

    #[tokio::test]
    async fn available_bytes_can_finish_a_partially_read_header() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (server, _) = listener.accept().await.unwrap();
        let mut pending = PendingRead::new(server);
        let prefix = b"GET /callback HTTP/1.1\r\nHost: localhost\r\n\r";

        client.write_all(prefix).await.unwrap();
        poll_fn(|context| {
            assert!(pending.poll(context).is_pending());
            if pending.filled == prefix.len() { Poll::Ready(()) } else { Poll::Pending }
        })
        .await;

        client.write_all(b"\n").await.unwrap();
        pending.stream.readable().await.unwrap();
        let (_, head) = pending.finish_available().unwrap();
        assert_eq!(head.as_slice(), b"GET /callback HTTP/1.1\r\nHost: localhost\r\n\r\n");
    }
}
