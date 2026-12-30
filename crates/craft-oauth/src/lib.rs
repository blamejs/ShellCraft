//! OAuth 2.0 sign-in for desktop apps: the authorization code flow with PKCE.
//!
//! A desktop app is a public client: it cannot keep a client secret, so it proves that the code it
//! redeems is the one its own request asked for with Proof Key for Code Exchange (PKCE,
//! [RFC 7636](https://www.rfc-editor.org/rfc/rfc7636)), using the `S256` method. The flow follows
//! [RFC 8252](https://www.rfc-editor.org/rfc/rfc8252), OAuth 2.0 for Native Apps: the app opens the
//! authorization request in the system browser, and the code comes back in one of two ways.
//!
//! - **Loopback redirect** ([RFC 8252 section 7.3](https://www.rfc-editor.org/rfc/rfc8252#section-7.3)):
//!   [`LoopbackListener`] binds `127.0.0.1` on a port the operating system picks, accepts the one
//!   redirect whose `state` matches the flow, answers it, and closes.
//! - **Paste-back**: the provider's page shows the code, the user copies it into the app, and
//!   [`AuthorizationFlow::check_pasted`] reads it as a redirect URL, its query, or a code and its
//!   state joined by `#`.
//!
//! The provider's endpoints, client id, scopes and any extra authorization parameters are data the
//! caller supplies in [`Endpoints`]. The crate holds no provider data.
//!
//! [`AuthorizationFlow::token_request`] returns the token request's URL and form body, and
//! [`parse_token_response`] reads the answer; neither opens a connection. With the `https`
//! feature, `TokenClient` sends the request: one HTTP/1.1 `POST` over TLS 1.2 or later, checked
//! against the web PKI roots, only to the hosts on the provider's allowlist, without following a
//! redirect, with the answer's size capped before it is read and a deadline the caller sets. It
//! connects directly, or through an HTTP proxy the caller sets (`Proxy`), with a `CONNECT` tunnel
//! that carries TLS to the token endpoint; [`parse_connect_reply`] reads the proxy's answer.
//! Without the feature the crate links no HTTP or TLS library, and the caller sends the request
//! over its own client.
//!
//! [`DeviceEndpoints`] and [`DeviceFlow`] implement the device authorization grant (RFC 8628).
//! The caller shows the verification URL and user code, then sends the token polls the flow schedules.
//!
//! # Secrets
//!
//! Authorization codes, PKCE verifiers, `state` values and tokens are kept in newtypes that do not
//! implement `Debug`, `Display`, `Clone` or `Serialize`, and that clear their memory when dropped.
//! [`Error`] never carries any of them. The `state` of a redirect is compared with the flow's in
//! constant time.
//!
//! # Threads and cost
//!
//! The crate starts no threads. [`LoopbackListener::wait`] drives reads for at most
//! [`MAX_CONNECTIONS`] connections concurrently in one future on the caller's Tokio runtime.
//! A connection that sends nothing does not hold up the browser's redirect. Starting a flow
//! reads 64 bytes from the operating system's random source and hashes 43 bytes with SHA-256.
//! Reading a redirect or a pasted code is linear in its length, which is bounded by
//! [`MAX_REQUEST_HEAD`] and [`MAX_PASTE_LEN`]. `TokenClient::send` is one future on the caller's
//! Tokio runtime that drives its own connection: per call, one TCP connection, one TLS handshake,
//! one request and an answer of at most [`MAX_TOKEN_RESPONSE`] bytes, and through a proxy one
//! more round trip for the `CONNECT` request and an answer head of at most [`MAX_PROXY_HEAD`]
//! bytes.

mod device;
mod endpoints;
mod error;
mod flow;
#[cfg(feature = "https")]
mod https;
mod loopback;
mod pkce;
mod proxy;
mod redirect;
mod secret;
mod text;
mod token;

#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub mod fuzzing;

pub use device::{DeviceAuthorizationRequest, DeviceEndpoints, DeviceFlow, DevicePoll};
pub use endpoints::Endpoints;
pub use error::{Error, ErrorCode, Field};
pub use flow::AuthorizationFlow;
#[cfg(feature = "https")]
pub use https::TokenClient;
pub use loopback::{LoopbackListener, MAX_CONNECTIONS, Pages};
pub use pkce::code_challenge;
#[cfg(feature = "https")]
pub use proxy::Proxy;
pub use proxy::{MAX_PROXY_HEAD, parse_connect_reply};
pub use redirect::{Callback, MAX_PASTE_LEN, MAX_REQUEST_HEAD, parse_callback};
pub use secret::{AccessToken, AuthorizationCode, CodeVerifier, RefreshToken};
pub use token::{MAX_TOKEN_RESPONSE, TokenRequest, Tokens, parse_token_response};
