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
/// Interim heads with a 1xx status other than 101 come before the final head and are skipped
/// ([RFC 9110 section 15.2](https://www.rfc-editor.org/rfc/rfc9110#section-15.2)). Returns
/// `Ok(None)` while the final head is not complete, and `Ok(Some(length))` once it is and its
/// status is a success (2xx), where `length` is the length of the interim heads and the final head
/// up to and including the empty line that ends it. A final head with another status, 101
/// included, fails with [`Error::ProxyRefused`]. A head that is not an HTTP/1.0 or HTTP/1.1 status
/// line followed by header lines, or a final head that does not end within [`MAX_PROXY_HEAD`]
/// bytes of the start of the answer, fails with [`Error::ProxyHttp`].
pub fn parse_connect_reply(data: &[u8]) -> Result<Option<usize>, Error> {
    ReplyReader::default().parse(data)
}

/// [`parse_connect_reply`] over an answer that arrives in pieces: it keeps its place between calls,
/// so bytes already read are not searched again.
#[derive(Default)]
struct ReplyReader {
    /// The end of the interim heads already read.
    start: usize,
    /// How many bytes have been searched for the empty line that ends a head.
    searched: usize,
}

impl ReplyReader {
    /// Reads `data`, the whole answer so far, which starts with the bytes of the call before.
    fn parse(&mut self, data: &[u8]) -> Result<Option<usize>, Error> {
        let window = data.get(..MAX_PROXY_HEAD).unwrap_or(data);
        loop {
            // The last three bytes searched may hold the start of the CRLF CRLF.
            let from = self.searched.saturating_sub(3).max(self.start);
            let Some(found) = window.get(from..).unwrap_or_default().windows(4).position(|four| four == b"\r\n\r\n") else {
                self.searched = window.len();
                return if data.len() >= MAX_PROXY_HEAD { Err(Error::ProxyHttp) } else { Ok(None) };
            };
            let end = from + found;
            let status = head_status(window.get(self.start..end).ok_or(Error::ProxyHttp)?)?;
            self.start = end + 4;
            match status {
                200..=299 => return Ok(Some(self.start)),
                100 | 102..=199 => {}
                _ => return Err(Error::ProxyRefused(status)),
            }
        }
    }
}

/// The status of one answer head, without the empty line that ends it.
fn head_status(head: &[u8]) -> Result<u16, Error> {
    if head.iter().any(|byte| byte.is_ascii_control() && !b"\r\n\t".contains(byte)) {
        return Err(Error::ProxyHttp);
    }
    // A reason phrase or a header value may hold bytes above ASCII (RFC 9110 section 5.5). Neither
    // is used, so such a byte may read as a replacement character.
    let head = String::from_utf8_lossy(head);
    // Lines end with CRLF; a bare CR or LF, or a header line without a field name and a colon, is
    // not HTTP. A line that starts with a space or tab continues the field line before it (RFC 9112
    // section 5.2).
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or(Error::ProxyHttp)?;
    if status_line.contains(['\r', '\n']) {
        return Err(Error::ProxyHttp);
    }
    for (index, line) in lines.enumerate() {
        let usable = if line.starts_with([' ', '\t']) { index > 0 && !line.contains(['\r', '\n']) } else { valid_header_line(line) };
        if !usable {
            return Err(Error::ProxyHttp);
        }
    }
    status(status_line.as_bytes()).ok_or(Error::ProxyHttp)
}

/// Whether `line` is a field name, an RFC 9110 token, followed at once by a colon and a value
/// ([RFC 9112 section 5.1](https://www.rfc-editor.org/rfc/rfc9112#section-5.1)).
fn valid_header_line(line: &str) -> bool {
    line.split_once(':').is_some_and(|(name, value)| {
        !name.is_empty()
            && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
            && !value.contains(['\r', '\n'])
    })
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
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio_rustls::rustls::pki_types::ServerName;
    use zeroize::Zeroizing;

    use super::{MAX_PROXY_HEAD, ReplyReader};
    use crate::endpoints::split_authority;
    use crate::error::{Error, Field};

    /// The longest proxy user name or password accepted, in bytes.
    const MAX_CREDENTIAL: usize = 1024;

    /// The start of the `Proxy-Authorization` header value, before the encoded credentials.
    const SCHEME: &[u8] = b"Basic ";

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
        authorization: Option<Zeroizing<Vec<u8>>>,
    }

    impl Proxy {
        /// The proxy at `host` and `port`, without credentials.
        ///
        /// `host` is a DNS name, an IPv4 address or an IPv6 address with or without its brackets.
        /// A DNS name is labels of ASCII letters, digits and hyphens separated by dots, without a
        /// trailing dot. A label has at most 63 bytes and the name at most 253, no label starts or
        /// ends with a hyphen, and the last label is not a decimal or `0x` hexadecimal number, so
        /// `127.1` is refused. Fails with [`Error::Invalid`] for [`Field::Proxy`] when `host` is not
        /// one of those or `port` is 0.
        pub fn new(host: &str, port: u16) -> Result<Self, Error> {
            let host = if host.parse::<IpAddr>().is_ok() {
                host
            } else {
                match split_authority(host) {
                    // `split_authority` checks a DNS name's characters; a server name also has the
                    // length limits of DNS.
                    Some((name, None)) if ServerName::try_from(name).is_ok() => name,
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
            // `encode_slice` writes straight into the cleared buffer; `encode_string` would leave a
            // copy in a buffer of its own.
            let mut value = Zeroizing::new(vec![0; SCHEME.len() + pair.len().div_ceil(3) * 4]);
            let (scheme, encoded) = value.split_at_mut(SCHEME.len());
            scheme.copy_from_slice(SCHEME);
            STANDARD.encode_slice(pair.as_bytes(), encoded).map_err(|_| Error::Invalid(Field::Proxy))?;
            self.authorization = Some(value);
            Ok(self)
        }

        /// Opens a TCP connection to the proxy, returning [`Error::ProxyConnect`] on failure.
        pub(crate) async fn connect(&self) -> Result<TcpStream, Error> {
            let tcp = TcpStream::connect((self.host.as_str(), self.port)).await.map_err(|_| Error::ProxyConnect)?;
            // The request and the TLS handshake each go out in one write. A failure here only
            // costs latency.
            let _ = tcp.set_nodelay(true);
            Ok(tcp)
        }

        /// Opens a tunnel on `stream` to `host` and `port`, the token endpoint.
        ///
        /// Fails with [`Error::ProxyConnect`] when the request cannot be sent,
        /// [`Error::ProxyRefused`] when the proxy answers with a final
        /// status that is not a success, and [`Error::ProxyHttp`] when its answer is not usable or more
        /// bytes arrive in the same read as a 2xx answer. Bytes that arrive later go to the TLS
        /// handshake, which fails on them. Nothing else is sent through a tunnel that failed.
        pub(crate) async fn tunnel<S: AsyncRead + AsyncWrite + Unpin>(&self, stream: &mut S, host: &str, port: u16) -> Result<(), Error> {
            stream.write_all(&self.request(host, port)).await.map_err(|_| Error::ProxyConnect)?;
            read_answer(stream).await
        }

        /// The `CONNECT` request for `host` and `port`, in memory that is cleared when dropped.
        fn request(&self, host: &str, port: u16) -> Zeroizing<Vec<u8>> {
            let authority = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
            let credentials = self.authorization.as_ref().map(|value| value.as_slice());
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

    /// Reads the proxy's answer to `CONNECT` from `stream`, as [`Proxy::tunnel`] describes.
    pub(crate) async fn read_answer<S: AsyncRead + Unpin>(stream: &mut S) -> Result<(), Error> {
        let mut head = vec![0u8; MAX_PROXY_HEAD];
        let mut filled = 0;
        let mut reply = ReplyReader::default();
        loop {
            let free = head.get_mut(filled..).ok_or(Error::ProxyHttp)?;
            let read = stream.read(free).await.map_err(|_| Error::ProxyHttp)?;
            if read == 0 {
                return Err(Error::ProxyHttp);
            }
            filled += read;
            match reply.parse(head.get(..filled).ok_or(Error::ProxyHttp)?)? {
                Some(length) if length == filled => return Ok(()),
                Some(_) => return Err(Error::ProxyHttp),
                None => {}
            }
        }
    }

    // A TCP socket can split an answer across reads at any byte, so the rule on bytes in the same
    // read as the answer is tested here with a stream that holds the whole answer before the read.
    #[cfg(test)]
    mod tests {
        use tokio::io::{AsyncWriteExt, duplex};

        use super::read_answer;
        use crate::error::Error;

        async fn answer(bytes: &[u8]) -> Result<(), Error> {
            let (mut client, mut proxy) = duplex(64 * 1024);
            proxy.write_all(bytes).await.unwrap();
            drop(proxy);
            read_answer(&mut client).await
        }

        #[tokio::test]
        async fn bytes_in_the_same_read_as_the_answer_are_refused() {
            assert_eq!(answer(b"HTTP/1.1 200 OK\r\n\r\n").await, Ok(()));
            assert_eq!(answer(b"HTTP/1.1 200 OK\r\n\r\nearly").await, Err(Error::ProxyHttp));
            assert_eq!(answer(b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\n\r\n").await, Ok(()));
            assert_eq!(answer(b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\n\r\nearly").await, Err(Error::ProxyHttp));
            assert_eq!(answer(b"HTTP/1.1 100 Continue\r\n\r\n").await, Err(Error::ProxyHttp));
        }

        #[tokio::test]
        async fn an_answer_that_arrives_a_byte_at_a_time_is_read() {
            // The stream holds one byte, so each read returns one.
            let (mut client, mut proxy) = duplex(1);
            let answer = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nX-Note: a\r\n\r\n";
            // The writer closes the stream after the answer, so a reader that misses the answer's
            // end fails.
            let write = async move { proxy.write_all(answer).await };
            let (read, written) = tokio::join!(read_answer(&mut client), write);
            written.unwrap();
            assert_eq!(read, Ok(()));
        }

        #[tokio::test]
        async fn the_reader_waits_past_an_interim_answer_for_the_final_one() {
            let (mut client, mut proxy) = duplex(64 * 1024);
            proxy.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await.unwrap();
            let mut reading = std::pin::pin!(read_answer(&mut client));
            // One poll reads the interim head and waits for more.
            let first = std::future::poll_fn(|cx| std::task::Poll::Ready(reading.as_mut().poll(cx))).await;
            assert!(first.is_pending(), "the reader stopped at an interim answer: {first:?}");
            proxy.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await.unwrap();
            assert_eq!(reading.await, Ok(()));
        }
    }
}
