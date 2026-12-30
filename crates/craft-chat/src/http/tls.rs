//! [`TlsConnector`]: TCP and TLS connections checked against the web PKI roots.

use std::sync::Arc;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore, crypto};
use tokio::net::TcpStream;

use super::{Connector, Endpoint, Io};
use crate::credential::BoxFuture;
use crate::error::Fault;

/// Opens TCP connections and makes a TLS session over each, checking the server's certificate
/// against the Mozilla root store as `webpki-roots` ships it. It offers only HTTP/1.1 by ALPN.
#[derive(Clone, Debug)]
pub struct TlsConnector {
    config: Arc<ClientConfig>,
}

impl TlsConnector {
    /// A connector with the safe default TLS versions of `rustls` and its `aws-lc-rs` cryptography.
    /// It offers the server the post-quantum key exchange `X25519MLKEM768` first, then the classical
    /// ones. Fails with [`Fault::Tls`] when that configuration cannot be built.
    pub fn new() -> Result<Self, Fault> {
        let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let mut config = ClientConfig::builder_with_provider(Arc::new(crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|_| Fault::Tls)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self { config: Arc::new(config) })
    }
}

impl Connector for TlsConnector {
    fn connect<'a>(&'a self, endpoint: &'a Endpoint) -> BoxFuture<'a, Result<Box<dyn Io>, Fault>> {
        Box::pin(async move {
            let name = ServerName::try_from(endpoint.host().to_owned()).map_err(|_| Fault::Connect)?;
            let tcp = TcpStream::connect((endpoint.host(), endpoint.port())).await.map_err(|_| Fault::Connect)?;
            // Small writes, such as a request head, go out at once. A failure here only costs
            // latency.
            let _ = tcp.set_nodelay(true);
            let tls = tokio_rustls::TlsConnector::from(Arc::clone(&self.config)).connect(name, tcp).await.map_err(|_| Fault::Tls)?;
            Ok(Box::new(tls) as Box<dyn Io>)
        })
    }
}
