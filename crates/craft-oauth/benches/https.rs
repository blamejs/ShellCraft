//! Time per token request sent by `TokenClient` to a local TLS server, printed as microseconds.
//!
//! Run with `cargo bench -p craft-oauth --bench https`. Each request opens a connection, runs a
//! TLS 1.3 handshake with the `X25519MLKEM768` key exchange and an ECDSA P-256 certificate, posts
//! the token request and reads a 145-byte answer. The second line sends the same requests through a
//! local proxy that answers each `CONNECT` and copies the bytes. The server and proxy run on the
//! same single-threaded runtime, so the time covers every side of the exchange.

use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, Instant};

use craft_oauth::{AuthorizationFlow, Endpoints, Proxy, TokenClient, TokenRequest};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

const ROUNDS: u32 = 500;
const ANSWER: &[u8] = br#"{"access_token":"at.0123456789abcdef","token_type":"Bearer","expires_in":28800,"refresh_token":"rt.0123456789abcdef","scope":"profile inference"}"#;

fn main() -> Result<(), Box<dyn Error>> {
    let mut params = CertificateParams::new(Vec::new())?;
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = CertifiedIssuer::self_signed(params, KeyPair::generate()?)?;
    let key = KeyPair::generate()?;
    let leaf = CertificateParams::new(vec!["127.0.0.1".to_owned()])?.signed_by(&key, &ca)?;
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![leaf.der().clone()], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())))?;
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let client = TokenClient::trusting(&["127.0.0.1"], &[ca.der().as_ref()])?;

    let runtime = tokio::runtime::Builder::new_current_thread().enable_io().build()?;
    runtime.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let mut spent = Duration::ZERO;
        for _ in 0..ROUNDS {
            let request = request(port)?;
            let start = Instant::now();
            tokio::try_join!(send(&client, &request), serve(&listener, &acceptor))?;
            spent += start.elapsed();
        }
        let micros = spent.as_micros() / u128::from(ROUNDS);
        println!("{:<40} {micros:>6} us", "send: connect, handshake, post, read");

        let relay = TcpListener::bind("127.0.0.1:0").await?;
        let proxied = client.clone().with_proxy(Proxy::new("127.0.0.1", relay.local_addr()?.port())?);
        let mut spent = Duration::ZERO;
        for _ in 0..ROUNDS {
            let request = request(port)?;
            let start = Instant::now();
            tokio::try_join!(send(&proxied, &request), tunnel(&relay, port), serve(&listener, &acceptor))?;
            spent += start.elapsed();
        }
        let micros = spent.as_micros() / u128::from(ROUNDS);
        println!("{:<40} {micros:>6} us", "send through a CONNECT proxy");
        Ok(())
    })
}

/// Sends `request` without a deadline. A failure ends the round, so the server and the proxy do not
/// wait for a connection that never comes.
async fn send(client: &TokenClient, request: &TokenRequest) -> Result<(), Box<dyn Error>> {
    client.send(request, std::future::pending()).await?;
    Ok(())
}

/// Accepts one connection as a proxy, answers its `CONNECT` request with 200 and copies bytes
/// between it and the server at `port` until both sides close.
async fn tunnel(relay: &TcpListener, port: u16) -> Result<(), Box<dyn Error>> {
    let (mut client, _) = relay.accept().await?;
    let mut read = Vec::new();
    let mut chunk = [0u8; 1024];
    while !read.ends_with(b"\r\n\r\n") {
        let n = client.read(&mut chunk).await?;
        if n == 0 {
            return Err("the client closed before the tunnel request ended".into());
        }
        read.extend_from_slice(chunk.get(..n).unwrap_or_default());
    }
    client.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await?;
    let mut server = TcpStream::connect(("127.0.0.1", port)).await?;
    // Either side may close without waiting for the other once the answer is read.
    let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
    Ok(())
}

fn request(port: u16) -> Result<TokenRequest, Box<dyn Error>> {
    let token_url = format!("https://127.0.0.1:{port}/oauth/token");
    let endpoints = Endpoints::new("https://auth.example/oauth/authorize", &token_url, "bench-client", &["profile", "inference"], &[])?;
    let flow = AuthorizationFlow::new(endpoints, "http://127.0.0.1:49152/callback")?;
    let url = flow.authorization_url();
    let state = url.split("state=").nth(1).and_then(|rest| rest.split('&').next()).unwrap_or_default().to_owned();
    let code = flow.check_pasted(&format!("{}#{state}", "c".repeat(64)))?;
    Ok(flow.token_request(code))
}

/// Accepts one connection, reads the request up to the end of its body and answers it.
async fn serve(listener: &TcpListener, acceptor: &TlsAcceptor) -> Result<(), Box<dyn Error>> {
    let (tcp, _) = listener.accept().await?;
    let mut tls = acceptor.accept(tcp).await?;
    let mut read = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = tls.read(&mut chunk).await?;
        if n == 0 {
            return Err("the client closed before the request ended".into());
        }
        read.extend_from_slice(chunk.get(..n).unwrap_or_default());
        let Some(end) = read.windows(4).position(|window| window == b"\r\n\r\n") else { continue };
        let head = String::from_utf8_lossy(read.get(..end).unwrap_or_default()).to_ascii_lowercase();
        let length: usize = head.lines().find_map(|line| line.strip_prefix("content-length:")).unwrap_or("0").trim().parse()?;
        if read.len() >= end + 4 + length {
            break;
        }
    }
    let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", ANSWER.len());
    tls.write_all(head.as_bytes()).await?;
    tls.write_all(ANSWER).await?;
    tls.shutdown().await?;
    Ok(())
}
