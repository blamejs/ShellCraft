//! An HTTP proxy that the token client reaches the token endpoint through, with a `CONNECT`
//! tunnel ([RFC 9110 section 9.3.6](https://www.rfc-editor.org/rfc/rfc9110#section-9.3.6)), and
//! the reader of the proxy's answer to `CONNECT`.

#[cfg(feature = "https")]
pub use client::Proxy;

use crate::error::Error;

/// The longest answer head read from a proxy, in bytes.
pub const MAX_PROXY_HEAD: usize = 8 * 1024;

/// Reads a proxy's answer to a `CONNECT` request from the bytes read so far.
///
/// Returns `Ok(None)` while the head is not complete, and `Ok(Some(length))` once it is and its
/// status is a success (2xx), where `length` is the length of the head up to and including the
/// empty line that ends it. A head with another status fails with [`Error::ProxyRefused`]. A head
/// that is not an HTTP/1.0 or HTTP/1.1 status line followed by header lines, or that does not end
/// within [`MAX_PROXY_HEAD`] bytes, fails with [`Error::ProxyHttp`].
pub fn parse_connect_reply(data: &[u8]) -> Result<Option<usize>, Error> {
    let window = data.get(..MAX_PROXY_HEAD).unwrap_or(data);
    let Some(end) = window.windows(4).position(|four| four == b"\r\n\r\n") else {
        return if data.len() >= MAX_PROXY_HEAD { Err(Error::ProxyHttp) } else { Ok(None) };
    };
    let head = window.get(..end).and_then(|head| std::str::from_utf8(head).ok()).ok_or(Error::ProxyHttp)?;
    if head.bytes().any(|byte| byte != b'\r' && byte != b'\n' && byte != b'\t' && !(0x20..0x7f).contains(&byte)) {
        return Err(Error::ProxyHttp);
    }
    // Lines end with CRLF; a bare CR or LF, or a header line without a colon, is not HTTP.
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or(Error::ProxyHttp)?;
    if status_line.contains(['\r', '\n']) || !lines.all(|line| line.contains(':') && !line.contains(['\r', '\n'])) {
        return Err(Error::ProxyHttp);
    }
    let status = status(status_line.as_bytes()).ok_or(Error::ProxyHttp)?;
    if (200..300).contains(&status) { Ok(Some(end + 4)) } else { Err(Error::ProxyRefused(status)) }
}

/// The status of `HTTP/1.0 200 ...` or `HTTP/1.1 200 ...`: three digits from 100 to 599, followed
/// by the end of the line or a space.
fn status(line: &[u8]) -> Option<u16> {
    let rest = line.strip_prefix(b"HTTP/1.1 ").or_else(|| line.strip_prefix(b"HTTP/1.0 "))?;
    let (digits, tail) = rest.split_at_checked(3)?;
    if !digits.iter().all(u8::is_ascii_digit) || !(tail.is_empty() || tail.starts_with(b" ")) {
        return None;
    }
    let status = digits.iter().fold(0u16, |value, digit| value * 10 + u16::from(digit - b'0'));
    (100..600).contains(&status).then_some(status)
}

#[cfg(feature = "https")]
mod client {
    use std::net::IpAddr;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use zeroize::Zeroizing;

    use super::{MAX_PROXY_HEAD, parse_connect_reply};
    use crate::endpoints::split_authority;
    use crate::error::{Error, Field};

    /// The longest proxy user name or password accepted, in bytes.
    const MAX_CREDENTIAL: usize = 1024;

    /// An HTTP proxy that a [`crate::TokenClient`] opens a `CONNECT` tunnel through.
    ///
    /// The client sends `CONNECT host:port` for the token endpoint, and runs TLS with the token
    /// endpoint through the tunnel, so the proxy sees the endpoint's host and port but not the
    /// request. The proxy's user name and password, when set, are sent in a
    /// `Proxy-Authorization: Basic` header ([RFC 7617](https://www.rfc-editor.org/rfc/rfc7617)),
    /// which the connection to the proxy carries unencrypted. They are kept in memory that is
    /// cleared when dropped, and [`Proxy`] does not implement `Debug`, `Display` or `Serialize`.
    pub struct Proxy {
        /// The host to connect to, without IPv6 brackets.
        host: String,
        port: u16,
        /// The `Proxy-Authorization` header value.
        authorization: Option<Zeroizing<String>>,
    }

    impl Proxy {
        /// The proxy at `host` and `port`, without credentials.
        ///
        /// `host` is a DNS name, an IPv4 address or an IPv6 address with or without its brackets.
        /// A DNS name is labels of ASCII letters, digits and hyphens separated by dots, without a
        /// trailing dot, and no label starts or ends with a hyphen. Fails with [`Error::Invalid`]
        /// for [`Field::Proxy`] when `host` is not one of those or `port` is 0.
        pub fn new(host: &str, port: u16) -> Result<Self, Error> {
            let host = if host.parse::<IpAddr>().is_ok() {
                host
            } else {
                match split_authority(host) {
                    Some((name, None)) => name,
                    _ => return Err(Error::Invalid(Field::Proxy)),
                }
            };
            if port == 0 {
                return Err(Error::Invalid(Field::Proxy));
            }
            Ok(Self { host: host.to_owned(), port, authorization: None })
        }

        /// The same proxy, with the user name and password it asks for.
        ///
        /// Each is at most 1024 bytes without control characters, and the user name has no
        /// colon (RFC 7617 section 2). Fails with [`Error::Invalid`] for [`Field::Proxy`]
        /// otherwise.
        pub fn with_basic_auth(mut self, user: &str, password: &str) -> Result<Self, Error> {
            let usable = |value: &str| value.len() <= MAX_CREDENTIAL && !value.chars().any(char::is_control);
            if !usable(user) || !usable(password) || user.contains(':') {
                return Err(Error::Invalid(Field::Proxy));
            }
            let mut pair = Zeroizing::new(String::with_capacity(user.len() + 1 + password.len()));
            pair.push_str(user);
            pair.push(':');
            pair.push_str(password);
            let mut value = Zeroizing::new(String::with_capacity(6 + pair.len().div_ceil(3) * 4));
            value.push_str("Basic ");
            STANDARD.encode_string(pair.as_bytes(), &mut value);
            self.authorization = Some(value);
            Ok(self)
        }

        /// Connects to the proxy and opens a tunnel to `host` and `port`, the token endpoint.
        ///
        /// Fails with [`Error::ProxyConnect`] when the proxy cannot be reached or the connection
        /// breaks while the request is sent, [`Error::ProxyRefused`] when it answers with a status
        /// that is not a success, and [`Error::ProxyHttp`] when its answer is not usable or more
        /// bytes arrive in the same read as its answer. Bytes that arrive later go to the TLS
        /// handshake, which fails on them. Nothing else is sent through a tunnel that failed.
        pub(crate) async fn tunnel(&self, host: &str, port: u16) -> Result<TcpStream, Error> {
            let mut tcp = TcpStream::connect((self.host.as_str(), self.port)).await.map_err(|_| Error::ProxyConnect)?;
            // The request and the TLS handshake each go out in one write. A failure here only
            // costs latency.
            let _ = tcp.set_nodelay(true);
            tcp.write_all(&self.request(host, port)).await.map_err(|_| Error::ProxyConnect)?;

            let mut head = vec![0u8; MAX_PROXY_HEAD];
            let mut filled = 0;
            loop {
                let free = head.get_mut(filled..).ok_or(Error::ProxyHttp)?;
                let read = tcp.read(free).await.map_err(|_| Error::ProxyHttp)?;
                if read == 0 {
                    return Err(Error::ProxyHttp);
                }
                filled += read;
                match parse_connect_reply(head.get(..filled).ok_or(Error::ProxyHttp)?)? {
                    Some(length) if length == filled => return Ok(tcp),
                    Some(_) => return Err(Error::ProxyHttp),
                    None => {}
                }
            }
        }

        /// The `CONNECT` request for `host` and `port`, in memory that is cleared when dropped.
        fn request(&self, host: &str, port: u16) -> Zeroizing<Vec<u8>> {
            let authority = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
            let credentials = self.authorization.as_ref().map(|value| value.as_bytes());
            let parts = [
                b"CONNECT ".as_slice(),
                authority.as_bytes(),
                b" HTTP/1.1\r\nHost: ",
                authority.as_bytes(),
                b"\r\n",
                if credentials.is_some() { b"Proxy-Authorization: ".as_slice() } else { b"" },
                credentials.unwrap_or_default(),
                if credentials.is_some() { b"\r\n".as_slice() } else { b"" },
                b"\r\n",
            ];
            // The buffer is sized once, so it never reallocates and leaves no copy of the
            // credentials in freed memory.
            let mut request = Zeroizing::new(Vec::with_capacity(parts.iter().map(|part| part.len()).sum()));
            for part in parts {
                request.extend_from_slice(part);
            }
            request
        }
    }
}
