//! The OAuth 2.0 device authorization grant (RFC 8628).

use std::net::IpAddr;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::de::{Read, StrRead};
use serde_json::value::RawValue;
use zeroize::{Zeroize, Zeroizing};

use crate::endpoints::{check_client_id, check_form_url, check_scopes, check_token_url, check_url, split_authority};
use crate::error::{Error, Field};
use crate::text::{all_in, is_vschar};
use crate::token::{MAX_TOKEN_RESPONSE, TokenRequest, Tokens};

const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);
const MAX_DEVICE_CODE: usize = 16 * 1024;
const MAX_USER_CODE: usize = 128;

/// Endpoints and public client settings for a provider that offers the device grant.
pub struct DeviceEndpoints {
    authorization_url: String,
    token_url: String,
    verification_origin: String,
    client_id: String,
    scope: Option<String>,
}

impl DeviceEndpoints {
    /// Validates the two HTTPS endpoints and the HTTPS origin allowed for the browser step.
    ///
    /// The verification origin is supplied by the caller from provider settings. The response
    /// can select a path on that origin. The client id and scopes follow the same checks as the
    /// authorization code flow. The endpoint queries cannot repeat the form parameters.
    pub fn new(authorization_url: &str, token_url: &str, verification_origin: &str, client_id: &str, scopes: &[&str]) -> Result<Self, Error> {
        check_form_url(authorization_url, Field::DeviceAuthorizationUrl, &["client_id", "scope"])?;
        check_token_url(token_url)?;
        check_form_url(token_url, Field::TokenUrl, &["device_code"])?;
        check_url(verification_origin, Field::VerificationUrl)?;
        if verification_origin.strip_prefix("https://").is_some_and(|authority| authority.contains(['/', '?'])) {
            return Err(Error::Invalid(Field::VerificationUrl));
        }
        check_client_id(client_id)?;
        check_scopes(scopes)?;
        Ok(Self {
            authorization_url: authorization_url.to_owned(),
            token_url: token_url.to_owned(),
            verification_origin: verification_origin.to_owned(),
            client_id: client_id.to_owned(),
            scope: (!scopes.is_empty()).then(|| scopes.join(" ")),
        })
    }

    /// Builds the form request that starts a device grant. Parse its response with
    /// [`Self::accept_authorization`].
    pub fn authorization_request(&self) -> DeviceAuthorizationRequest {
        let client = ("client_id", self.client_id.as_str());
        DeviceAuthorizationRequest(match &self.scope {
            Some(scope) => TokenRequest::form(&self.authorization_url, &[client, ("scope", scope)]),
            None => TokenRequest::form(&self.authorization_url, &[client]),
        })
    }

    #[cfg(feature = "https")]
    pub(crate) fn token_url(&self) -> &str {
        &self.token_url
    }

    /// Receives the response at monotonic time `now`. Show the returned flow's verification URL
    /// and user code together. A complete verification URL from the provider is ignored.
    pub fn accept_authorization(&self, status: u16, body: &[u8], now: Instant) -> Result<DeviceFlow, Error> {
        if !(200..300).contains(&status) {
            return Err(Error::Status(status));
        }
        if body.len() > MAX_TOKEN_RESPONSE {
            return Err(Error::TooLarge);
        }
        let body = std::str::from_utf8(body).map_err(|_| Error::BadDeviceResponse)?;
        if !body.trim_start_matches([' ', '\t', '\r', '\n']).starts_with('{') {
            return Err(Error::BadDeviceResponse);
        }
        let wire: AuthorizationResponse<'_> = serde_json::from_str(body).map_err(|_| Error::BadDeviceResponse)?;
        if wire.error.is_some() || !all_in(&wire.user_code, MAX_USER_CODE, is_vschar) || wire.expires_in == 0 {
            return Err(Error::BadDeviceResponse);
        }
        check_url(&wire.verification_uri, Field::VerificationUrl)?;
        let trusted = origin(&self.verification_origin);
        let received = origin(&wire.verification_uri);
        match (trusted, received) {
            (Some((trusted_host, trusted_port)), Some((host, port))) if same_host(trusted_host, host) && trusted_port == port => {}
            _ => return Err(Error::Invalid(Field::VerificationUrl)),
        }
        let expires_at = now.checked_add(Duration::from_secs(wire.expires_in)).ok_or(Error::BadDeviceResponse)?;
        let interval = wire.interval.map_or(DEFAULT_INTERVAL, |seconds| Duration::from_secs(seconds.max(1)));
        Ok(DeviceFlow {
            token_url: self.token_url.clone(),
            client_id: self.client_id.clone(),
            user_code: wire.user_code,
            verification_uri: wire.verification_uri,
            device_code: decode_device_code(wire.device_code)?,
            expires_at,
            interval,
            phase: Phase::Waiting(next_poll(now, interval, expires_at)),
        })
    }
}

/// A form `POST` that starts a device authorization grant.
pub struct DeviceAuthorizationRequest(TokenRequest);

impl DeviceAuthorizationRequest {
    /// The device authorization endpoint.
    pub fn url(&self) -> &str {
        self.0.url()
    }

    /// The request body's media type.
    pub fn content_type(&self) -> &'static str {
        self.0.content_type()
    }

    /// The form fields sent to the device authorization endpoint.
    pub fn body(&self) -> &str {
        self.0.expose_body()
    }

    #[cfg(feature = "https")]
    pub(crate) fn form(&self) -> &TokenRequest {
        &self.0
    }
}

fn origin(url: &str) -> Option<(&str, u16)> {
    let authority = url.strip_prefix("https://")?.split(['/', '?']).next()?;
    let (host, port) = split_authority(authority)?;
    Some((host, port.unwrap_or(443)))
}

fn same_host(first: &str, second: &str) -> bool {
    match (first.parse::<IpAddr>(), second.parse::<IpAddr>()) {
        (Ok(first), Ok(second)) => first == second,
        (Err(_), Err(_)) => first.eq_ignore_ascii_case(second),
        _ => false,
    }
}

fn decode_device_code(raw: &RawValue) -> Result<Zeroizing<String>, Error> {
    let encoded = raw.get();
    let mut input = StrRead::new(encoded);
    if input.next().map_err(|_| Error::BadDeviceResponse)? != Some(b'"') {
        return Err(Error::BadDeviceResponse);
    }
    // RawValue lets serde validate the envelope without decoding this field into its own buffer.
    // StrRead's doc-hidden string reader is the boundary that gives us control of the scratch
    // buffer. It borrows unescaped input and otherwise uses that buffer. Reserve the whole encoded
    // length, which bounds the decoded bytes, before it can contain any secret.
    let mut scratch = Zeroizing::new(Vec::with_capacity(if encoded.contains('\\') { encoded.len() } else { 0 }));
    let decoded = input.parse_str(&mut scratch).map_err(|_| Error::BadDeviceResponse)?;
    if !all_in(&decoded, MAX_DEVICE_CODE, is_vschar) {
        return Err(Error::BadDeviceResponse);
    }
    Ok(Zeroizing::new(decoded.to_owned()))
}

#[derive(Deserialize)]
struct AuthorizationResponse<'a> {
    #[serde(borrow)]
    device_code: &'a RawValue,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    interval: Option<u64>,
    error: Option<IgnoredAny>,
}

enum Phase {
    Waiting(Instant),
    Polling,
    Finished,
}

/// The next action for a device grant.
pub enum DevicePoll {
    /// Wait until this monotonic time, which will be no later than the local expiration.
    WaitUntil(Instant),
    /// Send the token request once and supply its result through [`DeviceFlow::complete_poll`].
    Send(TokenRequest),
}

/// One device grant. It permits at most one token request at a time and clears its device code
/// when stopped, failed or completed. Dropping it also clears the code.
pub struct DeviceFlow {
    token_url: String,
    client_id: String,
    user_code: String,
    verification_uri: String,
    device_code: Zeroizing<String>,
    expires_at: Instant,
    interval: Duration,
    phase: Phase,
}

impl DeviceFlow {
    /// The checked HTTPS URL the user opens.
    pub fn verification_uri(&self) -> &str {
        &self.verification_uri
    }

    /// The short code the user enters at the verification URL.
    pub fn user_code(&self) -> &str {
        &self.user_code
    }

    /// The monotonic time at which the caller should cancel any outstanding request.
    pub fn expires_at(&self) -> Instant {
        self.expires_at
    }

    /// Returns when to poll or releases one request. Do not send a request after
    /// [`Self::expires_at`].
    pub fn poll(&mut self, now: Instant) -> Result<DevicePoll, Error> {
        self.check_active(now)?;
        let Phase::Waiting(ready) = self.phase else { return Err(Error::DevicePollState) };
        if now < ready {
            return Ok(DevicePoll::WaitUntil(ready));
        }
        self.phase = Phase::Polling;
        let form =
            TokenRequest::form(&self.token_url, &[("grant_type", DEVICE_GRANT), ("device_code", &self.device_code), ("client_id", &self.client_id)]);
        Ok(DevicePoll::Send(form.expiring_at(self.expires_at)))
    }

    /// Handles the result of the outstanding poll at monotonic time `now`.
    ///
    /// An approved grant returns tokens. Pending authorization, a slowdown or a timeout schedules
    /// the next poll and returns `None`. Any other result stops the flow.
    pub fn complete_poll(&mut self, now: Instant, result: Result<Tokens, Error>) -> Result<Option<Tokens>, Error> {
        self.check_active(now)?;
        if !matches!(self.phase, Phase::Polling) {
            return Err(Error::DevicePollState);
        }
        let terminal = match result {
            Ok(tokens) => {
                self.stop();
                return Ok(Some(tokens));
            }
            Err(Error::Timeout) => {
                self.interval = self.interval.saturating_mul(2);
                None
            }
            Err(Error::Refused { status, code }) => match code.as_str() {
                "authorization_pending" => None,
                "slow_down" => {
                    self.interval = self.interval.saturating_add(DEFAULT_INTERVAL);
                    None
                }
                "access_denied" => Some(Error::DeviceDenied),
                "expired_token" => Some(Error::DeviceExpired),
                _ => Some(Error::Status(status)),
            },
            Err(error) => Some(error),
        };
        if let Some(error) = terminal {
            self.stop();
            return Err(error);
        }
        self.phase = Phase::Waiting(next_poll(now, self.interval, self.expires_at));
        Ok(None)
    }

    /// Stops polling and clears the device code. The caller also drops any request it owns.
    pub fn stop(&mut self) {
        self.phase = Phase::Finished;
        self.device_code.zeroize();
    }

    fn check_active(&mut self, now: Instant) -> Result<(), Error> {
        if matches!(self.phase, Phase::Finished) {
            return Err(Error::DevicePollState);
        }
        if now >= self.expires_at {
            self.stop();
            return Err(Error::DeviceExpired);
        }
        Ok(())
    }
}

fn next_poll(now: Instant, interval: Duration, expires_at: Instant) -> Instant {
    now.checked_add(interval).map_or(expires_at, |next| next.min(expires_at))
}
