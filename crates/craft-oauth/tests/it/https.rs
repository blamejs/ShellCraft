//! The HTTPS client against a local TLS server whose certificate is made for each test.

use std::io::ErrorKind;
use std::pin::pin;
use std::sync::Arc;

use craft_oauth::{AuthorizationFlow, Endpoints, Error, Field, MAX_TOKEN_RESPONSE, TokenClient, TokenRequest};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::crypto::{CryptoProvider, aws_lc_rs};
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::version::TLS12;
use tokio_rustls::rustls::{DEFAULT_VERSIONS, ServerConfig, SupportedProtocolVersion};

use crate::support::{CLIENT, param};

const CODE: &str = "test-code-0123";

/// A certificate authority made for one test, and a server certificate for `127.0.0.1` that it
/// signed.
struct Pki {
    ca: CertificateDer<'static>,
    acceptor: TlsAcceptor,
}

fn pki() -> Pki {
    pki_for(DEFAULT_VERSIONS)
}

fn pki_for(versions: &[&'static SupportedProtocolVersion]) -> Pki {
    pki_with(aws_lc_rs::default_provider(), versions)
}

fn pki_with(provider: CryptoProvider, versions: &[&'static SupportedProtocolVersion]) -> Pki {
    let mut params = CertificateParams::new(Vec::new()).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap();
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["127.0.0.1".to_owned()]).unwrap().signed_by(&key, &ca).unwrap();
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
    let token_url = format!("https://127.0.0.1:{port}/oauth/token?tenant=t");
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
        let pki = pki_with(CryptoProvider { kx_groups: vec![group], ..aws_lc_rs::default_provider() }, DEFAULT_VERSIONS);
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
    let client = TokenClient::new(&["127.0.0.1"]).unwrap();
    let request = request(443);
    assert_eq!(runtime.block_on(client.send(&request, std::future::ready(()))).err(), Some(Error::Timeout));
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
    let pki = pki_for(&[&TLS12]);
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
