//! The `https` feature: [`TokenClient`], which sends a [`TokenRequest`] to the token endpoint and
//! reads the answer.

use std::future::Future;
use std::io::{self, IoSlice};
use std::net::IpAddr;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;

use bytes::Buf;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{ACCEPT, CONTENT_LENGTH, CONTENT_TYPE, HOST};
use hyper::{Method, Uri};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore, crypto, version};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use zeroize::Zeroizing;

use crate::device::{DeviceEndpoints, DeviceFlow};
use crate::endpoints::{check_token_url, check_url, split_authority};
use crate::error::{Error, Field};
use crate::proxy::Proxy;
use crate::token::{MAX_TOKEN_RESPONSE, TokenRequest, Tokens, parse_token_response};

/// The most hosts an allowlist may hold.
const MAX_HOSTS: usize = 64;

/// Sends token requests over HTTPS to the hosts of one provider's allowlist.
///
/// Each [`TokenClient::send`] opens one connection, checks the server's certificate against the
/// Mozilla root store as `webpki-roots` ships it, with TLS 1.2 or 1.3 and the `aws-lc-rs`
/// cryptography of `rustls`, sends one HTTP/1.1 `POST`, reads the answer and closes the
/// connection. In TLS 1.3 it offers the server the post-quantum key exchange `X25519MLKEM768`
/// first, then the classical ones. The client connects directly or through the [`Proxy`] set by
/// [`TokenClient::with_proxy`]. It reads no proxy from the environment. Clones share the TLS
/// configuration and the proxy.
#[derive(Clone)]
pub struct TokenClient {
    config: Arc<ClientConfig>,
    hosts: Arc<[Host]>,
    proxy: Option<Arc<Proxy>>,
}

/// A host on an allowlist: a DNS name in lowercase, or an IP address.
#[derive(PartialEq, Eq)]
enum Host {
    Name(String),
    Ip(IpAddr),
}

impl Host {
    /// Reads a host as it appears in a URL: a DNS name that `rustls` accepts as a server name, an
    /// IPv4 address, or an IPv6 address with or without its brackets.
    fn parse(host: &str) -> Option<Self> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Some(Self::Ip(ip));
        }
        match split_authority(host)? {
            (name, None) => match name.parse::<IpAddr>() {
                Ok(ip) => Some(Self::Ip(ip)),
                Err(_) => {
                    ServerName::try_from(name).ok()?;
                    Some(Self::Name(name.to_ascii_lowercase()))
                }
            },
            (_, Some(_)) => None,
        }
    }
}

impl TokenClient {
    /// A client that sends requests only to `allowed_hosts` and trusts the web PKI roots.
    ///
    /// Each host is a DNS name, an IPv4 address or an IPv6 address, without a port; names are
    /// compared without regard to ASCII case, and any port is allowed. The list must hold 1 to 64
    /// hosts. Fails with [`Error::Invalid`] for [`Field::AllowedHost`] otherwise, and with
    /// [`Error::Tls`] when the TLS configuration cannot be built.
    pub fn new(allowed_hosts: &[&str]) -> Result<Self, Error> {
        Self::build(allowed_hosts, RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() })
    }

    /// For tests: a client like [`TokenClient::new`] that trusts only `roots`, DER-encoded
    /// certificates, instead of the web PKI roots.
    #[cfg(feature = "testing")]
    pub fn trusting(allowed_hosts: &[&str], roots: &[&[u8]]) -> Result<Self, Error> {
        let mut store = RootCertStore::empty();
        for root in roots {
            store.add(rustls::pki_types::CertificateDer::from(root.to_vec())).map_err(|_| Error::Tls)?;
        }
        Self::build(allowed_hosts, store)
    }

    fn build(allowed_hosts: &[&str], roots: RootCertStore) -> Result<Self, Error> {
        if allowed_hosts.is_empty() || allowed_hosts.len() > MAX_HOSTS {
            return Err(Error::Invalid(Field::AllowedHost));
        }
        let hosts = allowed_hosts.iter().map(|host| Host::parse(host)).collect::<Option<Arc<[Host]>>>().ok_or(Error::Invalid(Field::AllowedHost))?;
        let mut config = ClientConfig::builder_with_provider(Arc::new(crypto::aws_lc_rs::default_provider()))
            .with_protocol_versions(&[&version::TLS13, &version::TLS12])
            .map_err(|_| Error::Tls)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self { config: Arc::new(config), hosts, proxy: None })
    }

    /// The same client, sending every request through `proxy`.
    ///
    /// The allowlist is still checked against the token endpoint's host, before the proxy is
    /// reached, and the proxy needs no place on it. The client asks the proxy for a `CONNECT`
    /// tunnel to the token endpoint and runs TLS with the endpoint through it, checking the
    /// endpoint's certificate as without a proxy. When the proxy cannot be reached or refuses
    /// the tunnel, [`TokenClient::send`] fails with [`Error::ProxyConnect`],
    /// [`Error::ProxyRefused`] or [`Error::ProxyHttp`], and the token request is not sent.
    /// A TCP dial timeout during a device-token poll returns [`Error::Timeout`] for backoff.
    pub fn with_proxy(mut self, proxy: Proxy) -> Self {
        self.proxy = Some(Arc::new(proxy));
        self
    }

    /// Sends `request` to its token endpoint and reads the answer with [`parse_token_response`].
    ///
    /// The endpoint's host must be on the allowlist; otherwise the call fails with
    /// [`Error::HostNotAllowed`] before any connection is made. A redirect (3xx) fails with
    /// [`Error::Redirect`] and is not followed. An answer longer than [`MAX_TOKEN_RESPONSE`] fails
    /// with [`Error::TooLarge`], as soon as its `Content-Length` or the bytes read so far exceed
    /// the limit. When `deadline` completes first, the exchange stops, the connection closes and
    /// the call fails with [`Error::Timeout`]; pass `tokio::time::sleep(duration)` for a time
    /// limit. A deadline that has already completed fails the call before any connection is made, and
    /// one seen to complete before the TLS handshake ends fails it before the request is sent.
    /// Dropping the returned future closes the connection.
    ///
    /// Each call sends the request at most once. For an authorization code exchange that fails without an answer that
    /// [`parse_token_response`] reads (with [`Error::Timeout`] or [`Error::Http`], for example, or
    /// because the future was dropped), the provider may already have redeemed the code. A code may
    /// be used only once, and a second use can revoke the tokens issued for it
    /// ([RFC 6749 section 4.1.2](https://www.rfc-editor.org/rfc/rfc6749#section-4.1.2)), so start a
    /// new [`crate::AuthorizationFlow`] rather than sending `request` again.
    /// For a device grant, give the result to [`DeviceFlow::complete_poll`] to determine the next
    /// action. A TCP dial timeout during a device poll returns [`Error::Timeout`] for backoff.
    /// Device polls check the grant's absolute expiration immediately before forwarding each
    /// transport write or flush. Still supply a deadline future to end waits for I/O.
    ///
    /// A DNS name is looked up by the system resolver on the runtime's blocking threads. A lookup
    /// that has started runs to its end there after the deadline, and dropping the runtime waits
    /// for it unless the caller shuts it down with a timeout or in the background.
    pub async fn send(&self, request: &TokenRequest, deadline: impl Future<Output = ()>) -> Result<Tokens, Error> {
        let answer = self.post(request, Field::TokenUrl, deadline).await?;
        parse_token_response(answer.status, &answer.body)
    }

    /// Starts a device grant using the same HTTPS limits and deadline as [`Self::send`].
    /// Both network endpoints must belong to the provider's allowlist.
    pub async fn start_device(&self, endpoints: &DeviceEndpoints, deadline: impl Future<Output = ()>) -> Result<DeviceFlow, Error> {
        self.check_host(endpoints.token_url())?;
        let request = endpoints.authorization_request();
        let answer = self.post(request.form(), Field::DeviceAuthorizationUrl, deadline).await?;
        endpoints.accept_authorization(answer.status, &answer.body, Instant::now())
    }

    async fn post(&self, request: &TokenRequest, field: Field, deadline: impl Future<Output = ()>) -> Result<FormResponse, Error> {
        let target = self.target(request.url(), field)?;
        check_expiry(request)?;
        let mut deadline = pin!(deadline);
        // The deadline is polled first here, so one that has completed opens no connection, and one
        // seen to complete before the TLS handshake ends stops the call before the request is sent.
        let tls = tokio::select! {
            biased;
            () = &mut deadline => Err(Error::Timeout),
            tls = self.connect(&target, request.expires_at()) => tls,
        };
        check_expiry(request)?;
        let exchange = exchange(tls?, &target, request);
        if field == Field::DeviceAuthorizationUrl || request.expires_at().is_some() {
            // A device grant uses the deadline first even after TLS is ready. The caller may
            // apply a shorter per-request deadline as well as the expiry attached to the form.
            let result = tokio::select! {
                biased;
                () = &mut deadline => Err(Error::Timeout),
                result = exchange => result,
            };
            check_expiry(request)?;
            return result;
        }
        // The exchange is polled first here, so an answer that is complete when the deadline passes
        // is kept.
        tokio::select! {
            biased;
            result = exchange => result,
            () = &mut deadline => Err(Error::Timeout),
        }
    }

    /// Checks a token endpoint as [`TokenClient::send`] does before it connects, without opening a
    /// connection. Fails with [`Error::Invalid`] for [`Field::TokenUrl`] when `token_url` is not a
    /// token endpoint [`crate::Endpoints::new`] accepts or its host is a DNS name that `rustls`
    /// does not accept as a server name (a label longer than 63 bytes, for example), and then with
    /// [`Error::HostNotAllowed`] when its host is not on the allowlist.
    pub fn check_host(&self, token_url: &str) -> Result<(), Error> {
        self.target(token_url, Field::TokenUrl).map(|_| ())
    }

    fn target<'a>(&self, url: &'a str, field: Field) -> Result<Target<'a>, Error> {
        if field == Field::TokenUrl {
            check_token_url(url)?;
        } else {
            check_url(url, field)?;
        }
        let rest = url.strip_prefix("https://").ok_or(Error::Invalid(field))?;
        let (authority, tail) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        let (name, port) = split_authority(authority).ok_or(Error::Invalid(field))?;
        let host = Host::parse(name).ok_or(Error::Invalid(field))?;
        if !self.hosts.contains(&host) {
            return Err(Error::HostNotAllowed);
        }
        let path = if tail.starts_with('/') { tail.to_owned() } else { format!("/{tail}") };
        let path = path.parse::<Uri>().map_err(|_| Error::Invalid(field))?;
        Ok(Target { name, port: port.unwrap_or(443), authority, path, field })
    }

    /// Opens the connection to `target`, through the proxy when one is set, and checks the server's
    /// certificate.
    async fn connect(&self, target: &Target<'_>, expires_at: Option<Instant>) -> Result<EndpointTls, Error> {
        let name = ServerName::try_from(target.name.to_owned()).map_err(|_| Error::Invalid(target.field))?;
        let device_poll = expires_at.is_some();
        let tcp = match &self.proxy {
            Some(proxy) => proxy.connect().await.map_err(|error| dial_error(error.kind(), device_poll, Error::ProxyConnect))?,
            None => {
                let tcp =
                    TcpStream::connect((target.name, target.port)).await.map_err(|error| dial_error(error.kind(), device_poll, Error::Connect))?;
                // The request goes out in one write. A failure here only costs latency.
                let _ = tcp.set_nodelay(true);
                tcp
            }
        };
        let mut transport = WriteDeadline { inner: tcp, expires_at };
        if let Some(proxy) = &self.proxy {
            proxy.tunnel(&mut transport, target.name, target.port).await?;
        }
        tokio_rustls::TlsConnector::from(Arc::clone(&self.config))
            .connect(name, transport)
            .await
            .map_err(|_| if has_expired(expires_at) { Error::Timeout } else { Error::Tls })
    }
}

fn dial_error(kind: io::ErrorKind, device_poll: bool, connection_error: Error) -> Error {
    if device_poll && kind == io::ErrorKind::TimedOut { Error::Timeout } else { connection_error }
}

fn has_expired(expires_at: Option<Instant>) -> bool {
    expires_at.is_some_and(|end| Instant::now() >= end)
}

fn check_expiry(request: &TokenRequest) -> Result<(), Error> {
    if has_expired(request.expires_at()) { Err(Error::Timeout) } else { Ok(()) }
}

type EndpointTls = TlsStream<WriteDeadline<TcpStream>>;

/// Checks the grant's absolute deadline immediately before forwarding a write or flush to TCP.
struct WriteDeadline<S> {
    inner: S,
    expires_at: Option<Instant>,
}

impl<S> WriteDeadline<S> {
    fn check(&self) -> io::Result<()> {
        if has_expired(self.expires_at) { Err(io::ErrorKind::TimedOut.into()) } else { Ok(()) }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for WriteDeadline<S> {
    fn poll_read(self: Pin<&mut Self>, context: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(context, buffer)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for WriteDeadline<S> {
    fn poll_write(self: Pin<&mut Self>, context: &mut Context<'_>, buffer: &[u8]) -> Poll<io::Result<usize>> {
        self.check()?;
        Pin::new(&mut self.get_mut().inner).poll_write(context, buffer)
    }

    fn poll_write_vectored(self: Pin<&mut Self>, context: &mut Context<'_>, buffers: &[IoSlice<'_>]) -> Poll<io::Result<usize>> {
        self.check()?;
        Pin::new(&mut self.get_mut().inner).poll_write_vectored(context, buffers)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.check()?;
        Pin::new(&mut self.get_mut().inner).poll_flush(context)
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(context)
    }
}

/// Posts `request` over the connection and reads the answer.
async fn exchange(tls: EndpointTls, target: &Target<'_>, request: &TokenRequest) -> Result<FormResponse, Error> {
    let http = hyper::Request::builder()
        .method(Method::POST)
        .uri(target.path.clone())
        .header(HOST, target.authority)
        .header(CONTENT_TYPE, request.content_type())
        .header(ACCEPT, "application/json")
        .body(Full::new(SecretBytes::new(request.expose_body().as_bytes())))
        .map_err(|_| Error::Invalid(target.field))?;
    let (mut sender, connection) =
        hyper::client::conn::http1::Builder::new().max_buf_size(MAX_TOKEN_RESPONSE).handshake(TokioIo::new(tls)).await.map_err(|_| Error::Http)?;

    let exchange = async move {
        check_expiry(request)?;
        let response = sender.send_request(http).await.map_err(|_| Error::Http)?;
        read(response).await
    };
    // The connection is driven here rather than on a task of its own, so dropping this future
    // closes it. Once it ends, the exchange still reads what it delivered.
    let mut exchange = pin!(exchange);
    let mut connection = pin!(connection);
    let mut open = true;
    loop {
        tokio::select! {
            biased;
            result = &mut exchange => return result,
            // The exchange reads every failure from the response and its body.
            _ = &mut connection, if open => open = false,
        }
    }
}

/// Reads the answer: a redirect is refused before its body is read, and the body is read up to
/// [`MAX_TOKEN_RESPONSE`] into a buffer that is cleared when dropped.
async fn read(response: hyper::Response<Incoming>) -> Result<FormResponse, Error> {
    let status = response.status();
    if status.is_redirection() {
        return Err(Error::Redirect(status.as_u16()));
    }
    let declared = response.headers().get(CONTENT_LENGTH).and_then(|value| value.to_str().ok()).and_then(|value| value.parse::<u64>().ok());
    if declared.is_some_and(|length| length > MAX_TOKEN_RESPONSE as u64) {
        return Err(Error::TooLarge);
    }
    let mut body = response.into_body();
    // The buffer never grows, so it leaves no copy of a token behind in freed memory.
    let mut kept = Zeroizing::new(Vec::with_capacity(MAX_TOKEN_RESPONSE));
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame.map_err(|_| Error::Http)?.into_data() else { continue };
        if data.len() > MAX_TOKEN_RESPONSE - kept.len() {
            return Err(Error::TooLarge);
        }
        kept.extend_from_slice(&data);
    }
    Ok(FormResponse { status: status.as_u16(), body: kept })
}

struct FormResponse {
    status: u16,
    body: Zeroizing<Vec<u8>>,
}

/// The validated parts of an OAuth endpoint.
struct Target<'a> {
    /// The host to connect to and to check the certificate against, without IPv6 brackets.
    name: &'a str,
    port: u16,
    /// The `Host` header: the URL's authority as written.
    authority: &'a str,
    /// The request target: the path and query.
    path: Uri,
    /// The provider setting this URL came from.
    field: Field,
}

/// A request body that is cleared when dropped.
struct SecretBytes {
    bytes: Zeroizing<Vec<u8>>,
    read: usize,
}

impl SecretBytes {
    fn new(bytes: &[u8]) -> Self {
        Self { bytes: Zeroizing::new(bytes.to_vec()), read: 0 }
    }
}

impl Buf for SecretBytes {
    fn remaining(&self) -> usize {
        self.bytes.len() - self.read
    }

    fn chunk(&self) -> &[u8] {
        self.bytes.get(self.read..).unwrap_or_default()
    }

    fn advance(&mut self, count: usize) {
        self.read = self.read.saturating_add(count).min(self.bytes.len());
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, IoSlice};
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use std::time::Instant;

    use tokio::io::{AsyncWrite, AsyncWriteExt};

    use super::{WriteDeadline, dial_error};
    use crate::error::Error;

    #[test]
    fn only_a_device_poll_backs_off_for_a_tcp_dial_timeout() {
        for failure in [Error::Connect, Error::ProxyConnect] {
            assert_eq!(dial_error(io::ErrorKind::TimedOut, true, failure.clone()), Error::Timeout);
            assert_eq!(dial_error(io::ErrorKind::TimedOut, false, failure.clone()), failure);
            for kind in [io::ErrorKind::ConnectionRefused, io::ErrorKind::PermissionDenied, io::ErrorKind::NotFound] {
                assert_eq!(dial_error(kind, true, failure.clone()), failure);
            }
        }
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct CountingWriter {
        writes: usize,
        vectored_writes: usize,
        flushes: usize,
    }

    impl AsyncWrite for CountingWriter {
        fn poll_write(mut self: Pin<&mut Self>, _: &mut Context<'_>, buffer: &[u8]) -> Poll<io::Result<usize>> {
            self.writes += 1;
            Poll::Ready(Ok(buffer.len()))
        }

        fn poll_write_vectored(mut self: Pin<&mut Self>, _: &mut Context<'_>, buffers: &[IoSlice<'_>]) -> Poll<io::Result<usize>> {
            self.vectored_writes += 1;
            Poll::Ready(Ok(buffers.iter().map(|buffer| buffer.len()).sum()))
        }

        fn is_write_vectored(&self) -> bool {
            true
        }

        fn poll_flush(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.flushes += 1;
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn device_transport_does_not_forward_writes_or_flush_after_expiry() {
        let mut transport = WriteDeadline { inner: CountingWriter::default(), expires_at: None };
        let bytes = b"data";
        let buffers = [IoSlice::new(bytes), IoSlice::new(bytes)];
        assert_eq!(transport.write(bytes).await.unwrap(), bytes.len());
        assert_eq!(transport.write_vectored(&buffers).await.unwrap(), bytes.len() * buffers.len());
        transport.flush().await.unwrap();
        let forwarded = CountingWriter { writes: 1, vectored_writes: 1, flushes: 1 };
        assert_eq!(transport.inner, forwarded);

        transport.expires_at = Some(Instant::now());
        assert_eq!(transport.write(bytes).await.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(transport.write_vectored(&buffers).await.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(transport.flush().await.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(transport.inner, forwarded);
    }
}
