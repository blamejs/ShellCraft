//! The token request and its response (RFC 6749 sections 4.1.3, 4.1.4, 5.1 and 5.2).

use std::time::{Duration, Instant};

use serde::Deserialize;
use zeroize::Zeroizing;

use crate::error::{Error, ErrorCode};
use crate::secret::{AccessToken, RefreshToken};
use crate::text::{all_in, is_nqchar, is_vschar};

/// The longest token response read, in bytes. A longer one is refused.
pub const MAX_TOKEN_RESPONSE: usize = 64 * 1024;

/// The longest access or refresh token accepted, in bytes.
const MAX_TOKEN: usize = 16 * 1024;

/// An OAuth form `POST`, usually to the token endpoint.
///
/// The body may hold an authorization code, code verifier or device code, so it is cleared when the request is dropped.
/// Send it over HTTPS only, with `Content-Type` set to [`TokenRequest::content_type`] and
/// `Accept: application/json`.
pub struct TokenRequest {
    url: String,
    body: Zeroizing<String>,
    expires_at: Option<Instant>,
}

impl TokenRequest {
    pub(crate) fn form(url: &str, fields: &[(&str, &str)]) -> Self {
        // Each value byte encodes to at most three bytes. Avoid growing the string after
        // copying codes into it, which could leave a copy in the old allocation.
        let capacity = fields.iter().map(|(name, value)| name.len() + 2 + 3 * value.len()).sum();
        let mut body = Zeroizing::new(String::with_capacity(capacity));
        let mut form = form_urlencoded::Serializer::new(&mut *body);
        for (name, value) in fields {
            form.append_pair(name, value);
        }
        form.finish();
        Self { url: url.to_owned(), body, expires_at: None }
    }

    pub(crate) fn expiring_at(mut self, expires_at: Instant) -> Self {
        self.expires_at = Some(expires_at);
        self
    }

    /// A device grant's absolute deadline. Other token requests have no grant deadline.
    pub fn expires_at(&self) -> Option<Instant> {
        self.expires_at
    }

    /// The endpoint that receives this request.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The body's media type.
    pub fn content_type(&self) -> &'static str {
        "application/x-www-form-urlencoded"
    }

    /// The form body, which may include secret codes.
    pub fn expose_body(&self) -> &str {
        &self.body
    }
}

/// The tokens a successful token response carries.
pub struct Tokens {
    access: AccessToken,
    refresh: Option<RefreshToken>,
    expires_in: Option<Duration>,
    scope: Option<String>,
}

impl Tokens {
    /// The access token.
    pub fn access(&self) -> &AccessToken {
        &self.access
    }

    /// The refresh token, when the server issued one.
    pub fn refresh(&self) -> Option<&RefreshToken> {
        self.refresh.as_ref()
    }

    /// How long the access token lasts from when the response was received, when the server said.
    pub fn expires_in(&self) -> Option<Duration> {
        self.expires_in
    }

    /// The scopes granted, when the server listed them.
    pub fn scope(&self) -> Option<&str> {
        self.scope.as_deref()
    }

    /// Takes the tokens apart: the access token and the refresh token.
    pub fn into_parts(self) -> (AccessToken, Option<RefreshToken>) {
        (self.access, self.refresh)
    }
}

/// The fields of a token response that the crate reads; others are ignored.
#[derive(Deserialize)]
struct Wire {
    access_token: Option<Zeroizing<String>>,
    token_type: Option<String>,
    expires_in: Option<u64>,
    refresh_token: Option<Zeroizing<String>>,
    scope: Option<String>,
    error: Option<String>,
}

/// The one field of an error response that the crate reads; others, including the fields of a
/// success, are ignored.
#[derive(Deserialize)]
struct ErrorWire {
    error: Option<String>,
}

/// Reads the token endpoint's answer: its HTTP status and body.
///
/// A success (2xx) must be a JSON object with an `access_token` and a `token_type` of `Bearer`
/// (in any case), and may carry `expires_in` in whole seconds, a `refresh_token` and a `scope`;
/// anything else is [`Error::BadTokenResponse`]. Any other status gives [`Error::Refused`] when
/// the body is a JSON object with a well-formed `error`, whatever other fields it holds, and
/// [`Error::Status`] otherwise. A body longer than [`MAX_TOKEN_RESPONSE`] is not read.
pub fn parse_token_response(status: u16, body: &[u8]) -> Result<Tokens, Error> {
    let success = (200..300).contains(&status);
    let object = body.len() <= MAX_TOKEN_RESPONSE && body.iter().copied().find(|byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\r')) == Some(b'{');
    // The whole body must be UTF-8 (RFC 8259 section 8.1), fields the crate skips included.
    let Some(body) = object.then(|| std::str::from_utf8(body).ok()).flatten() else {
        return Err(if success { Error::BadTokenResponse } else { Error::Status(status) });
    };
    if !success {
        let code = serde_json::from_str::<ErrorWire>(body).ok().and_then(|wire| wire.error).and_then(|error| ErrorCode::parse(&error));
        return Err(code.map_or(Error::Status(status), |code| Error::Refused { status, code }));
    }
    let Ok(wire) = serde_json::from_str::<Wire>(body) else { return Err(Error::BadTokenResponse) };
    let bearer = wire.token_type.as_deref().is_some_and(|kind| kind.eq_ignore_ascii_case("bearer"));
    let token = |value: &Zeroizing<String>| all_in(value, MAX_TOKEN, is_vschar);
    let scope_ok = |scope: &str| scope.split(' ').all(|part| all_in(part, MAX_TOKEN_RESPONSE, is_nqchar));
    let usable = wire.error.is_none()
        && bearer
        && wire.access_token.as_ref().is_some_and(token)
        && wire.refresh_token.as_ref().is_none_or(token)
        && wire.scope.as_deref().is_none_or(scope_ok);
    let (true, Some(access)) = (usable, wire.access_token) else { return Err(Error::BadTokenResponse) };
    Ok(Tokens {
        access: AccessToken::new(access),
        refresh: wire.refresh_token.map(RefreshToken::new),
        expires_in: wire.expires_in.map(Duration::from_secs),
        scope: wire.scope,
    })
}
