//! The HTTPS client against a local TLS server whose certificate is made for each test.

use std::cell::Cell;
use std::io::ErrorKind;
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use craft_oauth::{
    AuthorizationFlow, DeviceEndpoints, DevicePoll, Endpoints, Error, Field, MAX_PROXY_HEAD, MAX_TOKEN_RESPONSE, Proxy, TokenClient, TokenRequest,
};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::crypto::{CryptoProvider, aws_lc_rs};
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::version::TLS12;
use tokio_rustls::rustls::{DEFAULT_VERSIONS, ServerConfig, SupportedProtocolVersion};

use crate::support::{CLIENT, param};

const CODE: &str = "test-code-0123";

/// A certificate authority made for one test, and a server certificate for one host that it
/// signed.
struct Pki {
    ca: CertificateDer<'static>,
    acceptor: TlsAcceptor,
}

/// A certificate for `127.0.0.1`.
fn pki() -> Pki {
    pki_for("127.0.0.1")
}

fn pki_for(host: &str) -> Pki {
    pki_with(host, DEFAULT_VERSIONS)
}

/// A certificate for `host`, on a server that speaks only `versions` of TLS.
fn pki_with(host: &str, versions: &[&'static SupportedProtocolVersion]) -> Pki {
    pki_with_provider(host, aws_lc_rs::default_provider(), versions)
}

fn pki_with_provider(host: &str, provider: CryptoProvider, versions: &[&'static SupportedProtocolVersion]) -> Pki {
    let mut params = CertificateParams::new(Vec::new()).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap();
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec![host.to_owned()]).unwrap().signed_by(&key, &ca).unwrap();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    let config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(versions)
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![leaf.der().clone()], key)
        .unwrap();
    Pki { ca: ca.der().clone(), acceptor: TlsAcceptor::from(Arc::new(config)) }
}

impl Pki {
    fn client(&self) -> TokenClient {
        TokenClient::trusting(&["127.0.0.1"], &[self.ca.as_ref()]).unwrap()
    }
}

/// A token request for `https://127.0.0.1:<port>/oauth/token?tenant=t`, made through a flow.
fn request(port: u16) -> TokenRequest {
    request_to("127.0.0.1", port)
}

/// A token request for `https://<host>:<port>/oauth/token?tenant=t`, made through a flow.
fn request_to(host: &str, port: u16) -> TokenRequest {
    let token_url = format!("https://{host}:{port}/oauth/token?tenant=t");
    let endpoints = Endpoints::new("https://auth.example/oauth/authorize", &token_url, CLIENT, &["profile"], &[]).unwrap();
    let flow = AuthorizationFlow::new(endpoints, "http://127.0.0.1:49152/callback").unwrap();
    let state = param(&flow.authorization_url(), "state").unwrap();
    let code = flow.check_pasted(&format!("{CODE}#{state}")).unwrap();
    flow.token_request(code)
}

/// What the server read: the request head and body.
struct Received {
    head: String,
    body: String,
}

/// Accepts one connection, reads one request, writes `reply` and closes. With `hold`, it tells
/// the test it has read the request and waits for the test to finish instead of answering.
async fn serve(
    listener: TcpListener,
    acceptor: TlsAcceptor,
    reply: Vec<u8>,
    hold: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
) -> Option<Received> {
    let (tcp, _) = listener.accept().await.unwrap();
    let mut tls = acceptor.accept(tcp).await.ok()?;
    let mut read = Vec::new();
    let mut chunk = [0u8; 4096];
    let received = loop {
        let n = tls.read(&mut chunk).await.unwrap();
        assert!(n > 0, "the client closed before the request ended");
        read.extend_from_slice(&chunk[..n]);
        let Some(end) = read.windows(4).position(|window| window == b"\r\n\r\n") else { continue };
        let head = String::from_utf8(read[..end].to_vec()).unwrap();
        let length: usize = head
            .lines()
            .find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").map(|value| value.trim().parse().unwrap()))
            .unwrap();
        if read.len() >= end + 4 + length {
            break Received { head, body: String::from_utf8(read[end + 4..end + 4 + length].to_vec()).unwrap() };
        }
    };
    if let Some((seen, done)) = hold {
        seen.send(()).unwrap();
        let _ = done.await;
        return Some(received);
    }
    // The client may close as soon as it has read enough; the rest of the reply is not needed.
    let _ = tls.write_all(&reply).await;
    let _ = tls.shutdown().await;
    Some(received)
}

/// A reply with a status line, headers and a body whose length is given.
fn reply(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut reply = format!("HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes();
    reply.extend_from_slice(body);
    reply
}

async fn exchange(reply: Vec<u8>) -> (Result<craft_oauth::Tokens, Error>, Option<Received>) {
    let pki = pki();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let request = request(port);
    let client = pki.client();
    tokio::join!(client.send(&request, std::future::pending()), serve(listener, pki.acceptor.clone(), reply, None))
}

#[tokio::test]
async fn device_grant_uses_the_same_https_client_for_authorization_and_tokens() {
    let pki = pki();
    let client = pki.client();
    let authorization = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let token = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let authorization_url = format!("https://{}/device?tenant=t", authorization.local_addr().unwrap());
    let token_url = format!("https://{}/token", token.local_addr().unwrap());
    let endpoints = DeviceEndpoints::new(&authorization_url, &token_url, "https://login.example", "fixture", &[]).unwrap();
    let body = br#"{"device_code":"device-fixture","user_code":"ABCD","verification_uri":"https://login.example/verify","expires_in":120}"#;
    let (flow, received) = tokio::join!(
        client.start_device(&endpoints, std::future::pending()),
        serve(authorization, pki.acceptor.clone(), reply("200 OK", "", body), None)
    );
    let received = received.unwrap();
    assert!(received.head.starts_with("POST /device?tenant=t HTTP/1.1"));
    assert_eq!(received.body, "client_id=fixture");

    let mut flow = flow.unwrap();
    let now = flow.expires_at() - Duration::from_secs(115);
    let DevicePoll::Send(request) = flow.poll(now).unwrap() else { panic!("the first poll is due at five seconds") };
    let body = br#"{"access_token":"synthetic-token","token_type":"Bearer"}"#;
    let (result, received) =
        tokio::join!(client.send(&request, std::future::pending()), serve(token, pki.acceptor.clone(), reply("200 OK", "", body), None));
    let received = received.unwrap();
    assert!(received.head.starts_with("POST /token HTTP/1.1"));
    assert_eq!(received.body, "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code&device_code=device-fixture&client_id=fixture");
    let tokens = flow.complete_poll(now, result).unwrap().unwrap();
    assert_eq!(tokens.access().expose_secret(), "synthetic-token");
}

#[tokio::test]
async fn a_token_request_is_posted_over_tls_and_its_answer_read() {
    let body = br#"{"access_token":"at-1","token_type":"Bearer","expires_in":3600,"refresh_token":"rt-1"}"#;
    let (tokens, received) = exchange(reply("200 OK", "Content-Type: application/json\r\n", body)).await;
    let tokens = tokens.unwrap();
    assert_eq!(tokens.access().expose_secret(), "at-1");
    assert_eq!(tokens.refresh().map(|token| token.expose_secret()), Some("rt-1"));

    let received = received.unwrap();
    let head = received.head.to_ascii_lowercase();
    assert!(head.starts_with("post /oauth/token?tenant=t http/1.1\r\n"), "{head}");
    assert!(head.contains("\r\ncontent-type: application/x-www-form-urlencoded"), "{head}");
    assert!(head.contains("\r\naccept: application/json"), "{head}");
    assert!(head.contains("\r\nhost: 127.0.0.1:"), "{head}");
    assert_eq!(param(&received.body, "code").as_deref(), Some(CODE));
    assert!(param(&received.body, "code_verifier").is_some_and(|verifier| verifier.len() == 43), "{}", received.body);
}

#[tokio::test]
async fn a_server_that_accepts_only_a_post_quantum_or_only_a_classical_key_exchange_answers() {
    for group in [aws_lc_rs::kx_group::X25519MLKEM768, aws_lc_rs::kx_group::X25519] {
        let pki = pki_with_provider("127.0.0.1", CryptoProvider { kx_groups: vec![group], ..aws_lc_rs::default_provider() }, DEFAULT_VERSIONS);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let request = request(listener.local_addr().unwrap().port());
        let answer = reply("200 OK", "", br#"{"access_token":"at-1","token_type":"Bearer"}"#);
        let served = tokio::spawn(serve(listener, pki.acceptor.clone(), answer, None));
        let tokens = pki.client().send(&request, std::future::pending()).await;
        assert_eq!(tokens.err(), None, "a server that accepts only {:?}", group.name());
        assert!(served.await.unwrap().is_some());
    }
}

#[tokio::test]
async fn a_host_off_the_allowlist_is_refused_before_connecting() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let request = request(listener.local_addr().unwrap().port());
    let pki = pki();
    let client = TokenClient::trusting(&["auth.example", "127.0.0.2", "[::1]"], &[pki.ca.as_ref()]).unwrap();
    // The deadline has already passed, so a client that went past the host check would fail with a timeout.
    assert_eq!(client.send(&request, std::future::ready(())).await.err(), Some(Error::HostNotAllowed));
    let accepted = listener.accept();
    assert!(matches!(&accepted, Err(error) if error.kind() == ErrorKind::WouldBlock), "the client connected: {accepted:?}");
}

#[test]
fn a_deadline_that_has_passed_ends_the_call_before_connecting() {
    // A runtime without an I/O driver: opening a socket on it panics.
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let direct = TokenClient::new(&["127.0.0.1"]).unwrap();
    let proxied = direct.clone().with_proxy(Proxy::new("127.0.0.1", 8080).unwrap());
    let request = request(443);
    for client in [proxied, direct] {
        assert_eq!(runtime.block_on(client.send(&request, std::future::ready(()))).err(), Some(Error::Timeout));
    }
}

#[tokio::test]
async fn an_allowlist_holds_hosts_without_ports() {
    let refused: [&[&str]; 5] = [&[], &["auth.example:443"], &["https://auth.example"], &["auth..example"], &["auth.example", ""]];
    for hosts in refused {
        assert_eq!(TokenClient::new(hosts).err(), Some(Error::Invalid(Field::AllowedHost)), "{hosts:?}");
    }
    assert!(TokenClient::new(&["Auth.Example", "127.0.0.1", "::1", "[::2]"]).is_ok());
}

#[tokio::test]
async fn a_redirect_is_refused() {
    let location = "Location: https://other.example/oauth/token\r\n";
    let (tokens, received) = exchange(reply("307 Temporary Redirect", location, br#"{"access_token":"a","token_type":"Bearer"}"#)).await;
    assert_eq!(tokens.err(), Some(Error::Redirect(307)));
    assert!(received.is_some());
}

#[tokio::test]
async fn an_answer_longer_than_the_limit_is_refused() {
    let json = br#"{"access_token":"at-1","token_type":"Bearer"}"#;
    let mut longest = json.to_vec();
    longest.resize(MAX_TOKEN_RESPONSE, b' ');
    let (tokens, _) = exchange(reply("200 OK", "", &longest)).await;
    assert_eq!(tokens.unwrap().access().expose_secret(), "at-1");

    // The declared length is refused before the body is read: the server sends only part of it.
    let mut declared = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", MAX_TOKEN_RESPONSE + 1).into_bytes();
    declared.extend_from_slice(json);
    let (tokens, _) = exchange(declared).await;
    assert_eq!(tokens.err(), Some(Error::TooLarge), "a declared length over the limit");

    let mut long = longest.clone();
    long.push(b' ');

    let mut chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
    for piece in long.chunks(4096) {
        chunked.extend_from_slice(format!("{:x}\r\n", piece.len()).as_bytes());
        chunked.extend_from_slice(piece);
        chunked.extend_from_slice(b"\r\n");
    }
    chunked.extend_from_slice(b"0\r\n\r\n");
    let (tokens, _) = exchange(chunked).await;
    assert_eq!(tokens.err(), Some(Error::TooLarge), "a body without a length that grows past the limit");
}

#[tokio::test]
async fn an_oauth_error_reply_gives_its_code_and_no_secret() {
    let (tokens, received) = exchange(reply("400 Bad Request", "", br#"{"error":"invalid_grant","error_description":"bad code"}"#)).await;
    let error = tokens.err().unwrap();
    assert!(matches!(&error, Error::Refused { status: 400, code } if code.as_str() == "invalid_grant"), "{error:?}");
    let verifier = param(&received.unwrap().body, "code_verifier").unwrap();
    for text in [format!("{error}"), format!("{error:?}")] {
        assert!(!text.contains(CODE) && !text.contains(&verifier), "{text}");
    }
}

#[tokio::test]
async fn a_certificate_outside_the_web_pki_is_refused() {
    let pki = pki();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let request = request(listener.local_addr().unwrap().port());
    let client = TokenClient::new(&["127.0.0.1"]).unwrap();
    let (tokens, received) = tokio::join!(client.send(&request, std::future::pending()), serve(listener, pki.acceptor.clone(), Vec::new(), None));
    assert_eq!(tokens.err(), Some(Error::Tls));
    assert!(received.is_none(), "the server read a request");
}

/// Sends a byte over a second local connection. The runtime polls its I/O to receive it, and so also
/// sees the bytes that already wait on every other socket.
async fn poll_io() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (near, far) = tokio::join!(TcpStream::connect(listener.local_addr().unwrap()), listener.accept());
    near.unwrap().write_all(b"x").await.unwrap();
    far.unwrap().0.read_exact(&mut [0]).await.unwrap();
}

#[tokio::test]
async fn a_deadline_that_passes_during_the_handshake_ends_the_call_before_the_request_is_sent() {
    // In TLS 1.2 the server's message ends the handshake, so the server can finish its side while
    // the client still has that message to read.
    let pki = pki_with("127.0.0.1", &[&TLS12]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let request = request(listener.local_addr().unwrap().port());
    let client = pki.client();
    let (pass, passed) = oneshot::channel::<()>();
    let mut call = pin!(client.send(&request, async {
        let _ = passed.await;
    }));
    let accept = async { pki.acceptor.accept(listener.accept().await.unwrap().0).await.unwrap() };
    let mut server = tokio::select! {
        biased;
        server = accept => server,
        result = &mut call => panic!("the call ended during the handshake: {:?}", result.err()),
    };
    // The call is polled next with both the end of the handshake and the deadline ready.
    poll_io().await;
    pass.send(()).unwrap();
    assert_eq!(call.await.err(), Some(Error::Timeout));
    let sent = server.read(&mut [0; 16]).await;
    assert!(!matches!(sent, Ok(1..)), "the client sent the request after the deadline");
}

#[tokio::test]
async fn a_device_poll_rechecks_the_deadline_after_tls_before_sending() {
    let pki = pki_with("127.0.0.1", &[&TLS12]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let token_url = format!("https://{}/token", listener.local_addr().unwrap());
    let endpoints = DeviceEndpoints::new("https://auth.example/device", &token_url, "https://login.example", "fixture", &[]).unwrap();
    let now = Instant::now();
    let body = br#"{"device_code":"device-fixture","user_code":"ABCD","verification_uri":"https://login.example/verify","expires_in":120}"#;
    let mut flow = endpoints.accept_authorization(200, body, now).unwrap();
    let DevicePoll::Send(request) = flow.poll(now + Duration::from_secs(5)).unwrap() else { panic!("the first device poll is due") };
    let client = pki.client();
    let after_tls = Cell::new(false);
    let checked = Cell::new(false);
    let deadline = std::future::poll_fn(|context| {
        if !after_tls.get() {
            return Poll::Pending;
        }
        if checked.replace(true) {
            return Poll::Ready(());
        }
        // Let the client's handshake complete, then expire immediately before HTTP is driven.
        context.waker().wake_by_ref();
        Poll::Pending
    });
    let mut call = pin!(client.send(&request, deadline));
    let accept = async { pki.acceptor.accept(listener.accept().await.unwrap().0).await.unwrap() };
    let mut server = tokio::select! {
        biased;
        server = accept => server,
        result = &mut call => panic!("the device poll ended during the handshake: {:?}", result.err()),
    };
    poll_io().await;
    after_tls.set(true);
    assert_eq!(call.await.err(), Some(Error::Timeout));
    let sent = server.read(&mut [0; 16]).await;
    assert!(!matches!(sent, Ok(1..)), "the server received a device poll after the deadline");
}

#[tokio::test]
async fn the_deadline_ends_an_exchange_the_server_does_not_answer() {
    let pki = pki();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let request = request(listener.local_addr().unwrap().port());
    let client = pki.client();
    let (seen_tx, seen_rx) = oneshot::channel();
    let (done_tx, done_rx) = oneshot::channel::<()>();
    let call = async {
        // The deadline passes once the server holds the whole request.
        let result = client
            .send(&request, async {
                let _ = seen_rx.await;
            })
            .await;
        drop(done_tx);
        result
    };
    let (tokens, received) = tokio::join!(call, serve(listener, pki.acceptor.clone(), Vec::new(), Some((seen_tx, done_rx))));
    assert_eq!(tokens.err(), Some(Error::Timeout));
    assert!(received.is_some());
}

/// What a proxy read: the `CONNECT` request head and, through a tunnel it did not open, every
/// byte the client sent after the head.
struct Proxied {
    head: String,
    after: Vec<u8>,
}

/// A proxy that accepts one connection, reads a `CONNECT` request and writes `answer`. With
/// `upstream`, it then connects to that port on `127.0.0.1` and copies bytes both ways until the
/// connections close. Without it, it closes its sending side and reads what the client sends
/// until the client closes. With `hold`, it tells the test it has read the request and waits for
/// the test to finish instead of answering.
async fn proxy(listener: TcpListener, answer: Vec<u8>, upstream: Option<u16>, hold: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>) -> Proxied {
    let (mut tcp, _) = listener.accept().await.unwrap();
    let mut read = Vec::new();
    let mut chunk = [0u8; 1024];
    let end = loop {
        let n = tcp.read(&mut chunk).await.unwrap();
        assert!(n > 0, "the client closed before the request ended");
        read.extend_from_slice(&chunk[..n]);
        if let Some(end) = read.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
    };
    let head = String::from_utf8(read[..end].to_vec()).unwrap();
    let mut after = read[end + 4..].to_vec();
    if let Some((seen, done)) = hold {
        seen.send(()).unwrap();
        let _ = done.await;
        return Proxied { head, after };
    }
    // The client may close as soon as it has read enough of the answer.
    let _ = tcp.write_all(&answer).await;
    match upstream {
        Some(port) => {
            let mut endpoint = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            endpoint.write_all(&after).await.unwrap();
            let _ = tokio::io::copy_bidirectional(&mut tcp, &mut endpoint).await;
        }
        None => {
            let _ = tcp.shutdown().await;
            let _ = tcp.read_to_end(&mut after).await;
        }
    }
    Proxied { head, after }
}

async fn relay() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

#[tokio::test]
async fn a_token_request_goes_through_the_proxy_with_tls_to_the_endpoint() {
    // Only the proxy can reach `provider.test`, and only the endpoint holds a certificate for it.
    let pki = pki_for("provider.test");
    let (endpoint, port) = relay().await;
    let (listener, proxy_port) = relay().await;
    let body = br#"{"access_token":"at-1","token_type":"Bearer"}"#;
    let served = tokio::spawn(serve(endpoint, pki.acceptor.clone(), reply("200 OK", "", body), None));
    let proxied = tokio::spawn(proxy(listener, b"HTTP/1.1 200 Connection established\r\n\r\n".to_vec(), Some(port), None));
    let client = TokenClient::trusting(&["provider.test"], &[pki.ca.as_ref()]).unwrap().with_proxy(Proxy::new("127.0.0.1", proxy_port).unwrap());

    let tokens = client.send(&request_to("provider.test", port), std::future::pending()).await;
    assert_eq!(tokens.unwrap().access().expose_secret(), "at-1");

    let head = proxied.await.unwrap().head;
    assert!(head.starts_with(&format!("CONNECT provider.test:{port} HTTP/1.1\r\n")), "{head}");
    assert!(head.contains(&format!("\r\nHost: provider.test:{port}")), "{head}");
    assert!(!head.to_ascii_lowercase().contains("proxy-authorization"), "{head}");
    let received = served.await.unwrap().unwrap();
    assert!(received.head.to_ascii_lowercase().contains("\r\nhost: provider.test:"), "{}", received.head);
    assert_eq!(param(&received.body, "code").as_deref(), Some(CODE));
}

#[tokio::test]
async fn a_tunnel_to_an_ipv6_endpoint_names_the_address_in_brackets() {
    let pki = pki_for("::1");
    let (endpoint, port) = relay().await;
    let (listener, proxy_port) = relay().await;
    let body = br#"{"access_token":"at-6","token_type":"Bearer"}"#;
    let served = tokio::spawn(serve(endpoint, pki.acceptor.clone(), reply("200 OK", "", body), None));
    // The proxy reaches the endpoint on `127.0.0.1`, so the test needs no IPv6 on the host.
    let proxied = tokio::spawn(proxy(listener, b"HTTP/1.1 200 Connection established\r\n\r\n".to_vec(), Some(port), None));
    let client = TokenClient::trusting(&["::1"], &[pki.ca.as_ref()]).unwrap().with_proxy(Proxy::new("127.0.0.1", proxy_port).unwrap());

    let tokens = client.send(&request_to("[::1]", port), std::future::pending()).await;
    assert_eq!(tokens.unwrap().access().expose_secret(), "at-6");

    let head = proxied.await.unwrap().head;
    assert!(head.starts_with(&format!("CONNECT [::1]:{port} HTTP/1.1\r\n")), "{head}");
    assert!(head.contains(&format!("\r\nHost: [::1]:{port}")), "{head}");
    served.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_refused_tunnel_carries_nothing_and_the_error_no_credentials() {
    let (listener, proxy_port) = relay().await;
    let password = random_password();
    let proxy_setting = Proxy::new("127.0.0.1", proxy_port).unwrap().with_basic_auth("user", &password).unwrap();
    let client = pki().client().with_proxy(proxy_setting);
    let answer = b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"proxy\"\r\nContent-Length: 0\r\n\r\n";

    // The proxy runs on a task of its own, so a client that fails without connecting fails the test
    // rather than leaving it waiting on the proxy.
    let proxied = tokio::spawn(proxy(listener, answer.to_vec(), None, None));
    let error = client.send(&request(443), std::future::pending()).await.err().unwrap();
    assert_eq!(error, Error::ProxyRefused(407));
    let proxied = proxied.await.unwrap();
    assert!(proxied.after.is_empty(), "the client sent {} bytes through a refused tunnel", proxied.after.len());

    let encoded = STANDARD.encode(format!("user:{password}"));
    let header = format!("Proxy-Authorization: Basic {encoded}");
    assert!(proxied.head.lines().any(|line| line == header), "the request does not carry the credentials");
    for text in [format!("{error}"), format!("{error:?}")] {
        assert!(!text.contains(&password) && !text.contains(&encoded), "the error shows the credentials");
    }
}

/// A proxy password made for one test from random bytes, so no fixed credential is in the source.
/// It holds a space and a colon, which `send` must pass through unchanged.
fn random_password() -> String {
    let mut bytes = [0_u8; 18];
    getrandom::fill(&mut bytes).unwrap();
    let (left, right) = bytes.split_at(9);
    format!("{} :{}", STANDARD.encode(left), STANDARD.encode(right))
}

#[tokio::test]
async fn a_broken_proxy_answer_fails_before_the_request_is_sent() {
    let mut long = b"HTTP/1.1 200 OK\r\nX-Pad: ".to_vec();
    long.resize(MAX_PROXY_HEAD + 1, b'a');
    let answers: [&[u8]; 4] = [b"", b"HTTP/1.1 200 OK\r\n", b"SSH-2.0-OpenSSH_9.9\r\n\r\n", &long];
    for answer in answers {
        let (listener, proxy_port) = relay().await;
        let client = pki().client().with_proxy(Proxy::new("127.0.0.1", proxy_port).unwrap());
        let proxied = tokio::spawn(proxy(listener, answer.to_vec(), None, None));
        let tokens = client.send(&request(443), std::future::pending()).await;
        let shown = String::from_utf8_lossy(&answer[..answer.len().min(24)]).into_owned();
        assert_eq!(tokens.err(), Some(Error::ProxyHttp), "{shown:?}");
        let proxied = proxied.await.unwrap();
        assert!(proxied.after.is_empty(), "the client sent {} bytes after {shown:?}", proxied.after.len());
    }
}

#[tokio::test]
async fn bytes_after_the_proxy_answer_never_carry_the_token_request() {
    // TCP may deliver `early` in the same read as the answer, which the client refuses, or in a
    // later one, which the TLS handshake fails on. Either way no HTTP request goes through.
    let (listener, proxy_port) = relay().await;
    let client = pki().client().with_proxy(Proxy::new("127.0.0.1", proxy_port).unwrap());
    let proxied = tokio::spawn(proxy(listener, b"HTTP/1.1 200 OK\r\n\r\nearly".to_vec(), None, None));
    let error = client.send(&request(443), std::future::pending()).await.err();
    assert!(matches!(error, Some(Error::ProxyHttp | Error::Tls)), "{error:?}");
    let proxied = proxied.await.unwrap();
    assert!(only_tls_handshake_records(&proxied.after), "the client sent {:?}", String::from_utf8_lossy(&proxied.after));
}

/// Whether `bytes` are whole TLS records of the handshake (content type 22) or alert (21) protocol,
/// which a client that fails its handshake may send, and nothing else.
fn only_tls_handshake_records(mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        let [21 | 22, _, _, high, low, payload @ ..] = bytes else {
            return false;
        };
        let length = usize::from(u16::from_be_bytes([*high, *low]));
        let Some(rest) = payload.get(length..) else {
            return false;
        };
        bytes = rest;
    }
    true
}

#[tokio::test]
async fn a_tunnel_opens_after_an_interim_1xx_answer() {
    let pki = pki_for("provider.test");
    let (endpoint, port) = relay().await;
    let (listener, proxy_port) = relay().await;
    let body = br#"{"access_token":"at-2","token_type":"Bearer"}"#;
    let served = tokio::spawn(serve(endpoint, pki.acceptor.clone(), reply("200 OK", "", body), None));
    let answer = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 Connection established\r\n\r\n".to_vec();
    let proxied = tokio::spawn(proxy(listener, answer, Some(port), None));
    let client = TokenClient::trusting(&["provider.test"], &[pki.ca.as_ref()]).unwrap().with_proxy(Proxy::new("127.0.0.1", proxy_port).unwrap());

    let tokens = client.send(&request_to("provider.test", port), std::future::pending()).await;
    assert_eq!(tokens.unwrap().access().expose_secret(), "at-2");
    proxied.await.unwrap();
    served.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_proxy_that_cannot_be_reached_fails_the_request() {
    // A socket that holds the port and does not listen on it, so connections to the port are refused
    // and nothing else can take it.
    let held = TcpSocket::new_v4().unwrap();
    held.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let client = pki().client().with_proxy(Proxy::new("127.0.0.1", held.local_addr().unwrap().port()).unwrap());
    assert_eq!(client.send(&request(443), std::future::pending()).await.err(), Some(Error::ProxyConnect));
    drop(held);
}

#[tokio::test]
async fn the_allowlist_is_checked_against_the_endpoint_not_the_proxy() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let proxy_setting = Proxy::new("127.0.0.1", listener.local_addr().unwrap().port()).unwrap();
    let pki = pki();
    let client = TokenClient::trusting(&["provider.test"], &[pki.ca.as_ref()]).unwrap().with_proxy(proxy_setting);
    // The endpoint is on the proxy's host, which is not on the allowlist. The deadline has already
    // passed, so a client that reached the proxy would fail with a timeout.
    assert_eq!(client.send(&request(443), std::future::ready(())).await.err(), Some(Error::HostNotAllowed));
    let accepted = listener.accept();
    assert!(matches!(&accepted, Err(error) if error.kind() == ErrorKind::WouldBlock), "the client reached the proxy: {accepted:?}");
}

#[tokio::test]
async fn the_deadline_ends_a_wait_for_a_proxy_that_does_not_answer() {
    let (listener, proxy_port) = relay().await;
    let client = pki().client().with_proxy(Proxy::new("127.0.0.1", proxy_port).unwrap());
    let (seen_tx, seen_rx) = oneshot::channel();
    let (done_tx, done_rx) = oneshot::channel::<()>();
    let proxied = tokio::spawn(proxy(listener, Vec::new(), None, Some((seen_tx, done_rx))));
    // The deadline passes once the proxy holds the whole tunnel request.
    let deadline = async {
        let _ = seen_rx.await;
    };
    assert_eq!(client.send(&request(443), deadline).await.err(), Some(Error::Timeout));
    drop(done_tx);
    let proxied = proxied.await.unwrap();
    assert!(proxied.head.starts_with("CONNECT 127.0.0.1:443 "), "{}", proxied.head);
}

#[test]
fn a_proxy_is_a_host_a_port_and_credentials_without_control_characters() {
    for host in ["", "proxy.example:8080", "http://proxy.example", "proxy..example", "[::1", "proxy_1.example", "proxy.example.", "-proxy.example"] {
        assert_eq!(Proxy::new(host, 8080).err(), Some(Error::Invalid(Field::Proxy)), "{host:?}");
    }
    // A host whose last label is a number is an IPv4 address in full dotted decimal or nothing.
    for host in ["127.1", "2130706433", "999.0.0.1", "127.0.0.0x1", "proxy.0"] {
        assert_eq!(Proxy::new(host, 8080).err(), Some(Error::Invalid(Field::Proxy)), "{host:?}");
    }
    // DNS allows 63 bytes in a label and 253 in a name.
    let label = "a".repeat(63);
    let longest = format!("{label}.{label}.{label}.{}", "a".repeat(61));
    assert!(longest.len() == 253 && Proxy::new(&longest, 8080).is_ok());
    for host in [format!("{longest}a"), format!("a{label}.example")] {
        assert_eq!(Proxy::new(&host, 8080).err(), Some(Error::Invalid(Field::Proxy)), "{} bytes", host.len());
    }
    assert_eq!(Proxy::new("proxy.example", 0).err(), Some(Error::Invalid(Field::Proxy)));
    for host in ["Proxy.Example", "10.0.0.1", "::1", "[::1]"] {
        assert!(Proxy::new(host, 8080).is_ok(), "{host:?}");
    }

    let long = "u".repeat(1025);
    let refused = [("a:b", "p"), ("user", "pass\r\nX-Other: 1"), (long.as_str(), "p"), ("user", long.as_str())];
    for (user, password) in refused {
        let proxy = Proxy::new("proxy.example", 8080).unwrap();
        assert_eq!(proxy.with_basic_auth(user, password).err(), Some(Error::Invalid(Field::Proxy)), "{user:?}");
    }
    for (user, password) in [("user", ""), ("", "p"), ("user", "p:a s"), ("\u{fc}ser", "p\u{e4}ss")] {
        assert!(Proxy::new("proxy.example", 8080).unwrap().with_basic_auth(user, password).is_ok(), "{user:?}");
    }
}
