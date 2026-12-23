//! A scripted authorization server, the provider data the tests use, and a raw HTTP client for the
//! loopback listener.

use craft_oauth::{Endpoints, TokenRequest, code_challenge};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub const AUTHORIZE: &str = "https://auth.example/oauth/authorize";
pub const TOKEN: &str = "https://auth.example/oauth/token";
pub const CLIENT: &str = "test-client";

pub fn endpoints() -> Endpoints {
    Endpoints::new(AUTHORIZE, TOKEN, CLIENT, &["profile", "inference"], &[("prompt", "login")]).unwrap()
}

/// The query parameters of a URL or form body, in order.
pub fn params(text: &str) -> Vec<(String, String)> {
    let query = text.split_once('?').map_or(text, |(_, query)| query);
    form_urlencoded::parse(query.as_bytes()).into_owned().collect()
}

pub fn param(text: &str, name: &str) -> Option<String> {
    params(text).into_iter().find(|(key, _)| key == name).map(|(_, value)| value)
}

struct Grant {
    code: String,
    challenge: String,
    redirect_uri: String,
    used: bool,
}

/// An authorization server that follows RFC 6749 and RFC 7636: it issues a code bound to the
/// request's code challenge and redirect URI, and redeems each code once, for the verifier whose
/// `S256` challenge matches.
#[derive(Default)]
pub struct ScriptedServer {
    grants: Vec<Grant>,
}

/// What the server sends back to the browser.
pub struct Issued {
    pub redirect_uri: String,
    pub code: String,
    pub state: String,
}

impl Issued {
    /// The redirect URL the browser is sent to.
    pub fn redirect_url(&self) -> String {
        let query = form_urlencoded::Serializer::new(String::new()).append_pair("code", &self.code).append_pair("state", &self.state).finish();
        format!("{}?{query}", self.redirect_uri)
    }
}

impl ScriptedServer {
    /// Answers an authorization request the user approved.
    pub fn authorize(&mut self, url: &str) -> Issued {
        assert!(url.starts_with(AUTHORIZE), "the request is not for the authorization endpoint");
        assert_eq!(param(url, "response_type").as_deref(), Some("code"));
        assert_eq!(param(url, "client_id").as_deref(), Some(CLIENT));
        assert_eq!(param(url, "code_challenge_method").as_deref(), Some("S256"));
        let challenge = param(url, "code_challenge").unwrap();
        let redirect_uri = param(url, "redirect_uri").unwrap();
        let state = param(url, "state").unwrap();
        let code = format!("code-{}-{}", self.grants.len(), &challenge[..8]);
        self.grants.push(Grant { code: code.clone(), challenge, redirect_uri: redirect_uri.clone(), used: false });
        Issued { redirect_uri, code, state }
    }

    /// Answers a token request with an HTTP status and a JSON body.
    pub fn redeem(&mut self, request: &TokenRequest) -> (u16, Vec<u8>) {
        assert_eq!(request.url(), TOKEN);
        assert_eq!(request.content_type(), "application/x-www-form-urlencoded");
        let body = request.expose_body();
        assert_eq!(param(body, "grant_type").as_deref(), Some("authorization_code"));
        assert_eq!(param(body, "client_id").as_deref(), Some(CLIENT));
        let refuse = (400, br#"{"error":"invalid_grant"}"#.to_vec());
        let (Some(code), Some(verifier), Some(redirect_uri)) = (param(body, "code"), param(body, "code_verifier"), param(body, "redirect_uri"))
        else {
            return refuse;
        };
        let Some(grant) = self.grants.iter_mut().find(|grant| grant.code == code) else { return refuse };
        if grant.used || grant.redirect_uri != redirect_uri || code_challenge(&verifier) != grant.challenge {
            return refuse;
        }
        grant.used = true;
        let token = format!(r#"{{"access_token":"at-{code}","token_type":"Bearer","expires_in":3600,"refresh_token":"rt-{code}"}}"#);
        (200, token.into_bytes())
    }
}

/// Sends `request` to the listener and reads the whole response.
pub async fn send(port: u16, request: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    String::from_utf8(response).unwrap()
}

/// A `GET` request for `target`.
pub fn get(target: &str) -> String {
    format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept: text/html\r\n\r\n")
}

/// The port of a loopback redirect URI.
pub fn port(redirect_uri: &str) -> u16 {
    let rest = redirect_uri.strip_prefix("http://127.0.0.1:").unwrap();
    rest.split('/').next().unwrap().parse().unwrap()
}

/// The path and query of a URL, as a browser sends them in its request line.
pub fn target(url: &str) -> &str {
    let rest = url.split_once("://").unwrap().1;
    &rest[rest.find('/').unwrap()..]
}
