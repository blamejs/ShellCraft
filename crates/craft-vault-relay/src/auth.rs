//! Signed requests.
//!
//! A device signs every request with its Ed25519 key. The signature covers the protocol version,
//! the environment, the host, the method, the path, the BLAKE3 hash of the body, the time, the
//! device's request counter and its device id ([`signed_message`]). The request carries the device
//! id, the time, the counter and the signature in one header value ([`Authorization`]):
//!
//! ```text
//! CraftVault device=<32 hex digits>,time=<seconds>,counter=<n>,signature=<128 hex digits>
//! ```
//!
//! The relay takes the host, the method, the path and the body from the request it received, and the
//! environment from its own configuration, so a request signed for one host or environment fails at
//! another. [`Verifier::check`] accepts a request within [`MAX_SKEW_SECS`] of the relay's clock and
//! with a counter higher than the last one the relay stored for the device. The relay stores the
//! counter of every accepted request, so a replay is refused for as long as it keeps that record.
//!
//! A relay checks the body's length with [`check_body_len`] before it looks the device up, so the
//! answer to a body that is too large does not depend on whether the device is enrolled.
//! [`Verifier::check`] checks the signature before the time and the counter, so a request that is
//! not signed by the device's key learns nothing from them.
//!
//! Signing and checking are pure functions of their arguments: they read no clock and keep no state.

use std::fmt;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

use crate::id::DeviceId;
use crate::route::{MAX_PATH_LEN, Route};
use crate::text::{decode_hex, parse_decimal, write_hex};

/// The largest request body, in bytes. A larger object is stored as several objects.
pub const MAX_BODY_LEN: usize = 1 << 20;

/// How far a request's time may be from the relay's clock, in seconds, in either direction.
pub const MAX_SKEW_SECS: u64 = 300;

/// The longest host name, in bytes, with its port.
pub const MAX_HOST_LEN: usize = 255;

/// The longest [`Authorization`] header value [`Authorization::parse`] reads, in bytes. The longest
/// valid value is 244 bytes.
pub const MAX_AUTHORIZATION_LEN: usize = 256;

/// The scheme name at the start of an [`Authorization`] header value.
pub const SCHEME: &str = "CraftVault";

/// The bytes every signed message starts with, so a signature over a request is never valid for
/// another use of the same key.
const DOMAIN: &[u8] = b"craft-vault-relay request\0";

/// A relay deployment. A request signed for one environment fails in the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Environment {
    /// The service devices use.
    Production,
    /// The test deployment, which holds only test vaults.
    Staging,
}

impl Environment {
    /// The environment id the signature covers: `prod` or `staging`.
    pub const fn id(self) -> &'static str {
        match self {
            Environment::Production => "prod",
            Environment::Staging => "staging",
        }
    }
}

/// What a request's signature covers besides the device, the time and the counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request<'a> {
    /// The environment the request is for.
    pub environment: Environment,
    /// The host the request is sent to, in lowercase, with a port when the URL has one.
    pub host: &'a str,
    /// The route, which gives the protocol version, the method and the path.
    pub route: &'a Route,
    /// The BLAKE3 hash of the body ([`body_hash`]).
    pub body_hash: [u8; 32],
}

/// The BLAKE3 hash of a request body; an empty body has a hash too.
pub fn body_hash(body: &[u8]) -> [u8; 32] {
    *blake3::hash(body).as_bytes()
}

/// The device id, time, counter and signature a request carries in its header.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Authorization {
    /// The device that signed the request.
    pub device: DeviceId,
    /// When the device signed it, in seconds since the Unix epoch, by the device's corrected clock.
    pub time: u64,
    /// The device's request counter, one higher than its previous request's.
    pub counter: u64,
    /// The Ed25519 signature over [`signed_message`].
    pub signature: [u8; 64],
}

impl fmt::Debug for Authorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Authorization")
            .field("device", &self.device)
            .field("time", &self.time)
            .field("counter", &self.counter)
            .finish_non_exhaustive()
    }
}

/// Why a request is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthError {
    /// The header value is not in the form [`Authorization::parse`] reads.
    Malformed,
    /// The host is empty, longer than [`MAX_HOST_LEN`], or has a character other than a lowercase
    /// letter, a digit, `-`, `.` or `:`.
    BadHost,
    /// The body is longer than [`MAX_BODY_LEN`].
    BodyTooLarge {
        /// The body's length in bytes.
        len: usize,
    },
    /// The request's time is more than the allowed skew away from the relay's clock.
    Stale {
        /// The request's time.
        time: u64,
        /// The relay's time.
        now: u64,
    },
    /// The signature does not match the request and the device's key.
    BadSignature,
    /// The counter is not higher than the last one stored for the device.
    Replayed {
        /// The request's counter.
        counter: u64,
        /// The last counter stored for the device.
        last: u64,
    },
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuthError::Malformed => f.write_str("the authorization header is malformed"),
            AuthError::BadHost => f.write_str("the host is not a lowercase host name"),
            AuthError::BodyTooLarge { len } => write!(f, "the body is {len} bytes, more than {MAX_BODY_LEN}"),
            AuthError::Stale { time, now } => write!(f, "the request's time {time} is too far from the relay's time {now}"),
            AuthError::BadSignature => f.write_str("the signature does not match"),
            AuthError::Replayed { counter, last } => write!(f, "counter {counter} is not higher than the last accepted counter {last}"),
        }
    }
}

impl std::error::Error for AuthError {}

/// Refuses a body longer than [`MAX_BODY_LEN`] as [`AuthError::BodyTooLarge`]. It reads only the
/// length, so a relay can call it before it looks up the device that signed the request.
pub const fn check_body_len(len: usize) -> Result<(), AuthError> {
    if len > MAX_BODY_LEN { Err(AuthError::BodyTooLarge { len }) } else { Ok(()) }
}

/// Whether `host` is a host name the protocol signs: 1 to [`MAX_HOST_LEN`] bytes of lowercase
/// letters, digits, `-`, `.` and `:`.
fn valid_host(host: &str) -> bool {
    (1..=MAX_HOST_LEN).contains(&host.len()) && host.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b':'))
}

/// Appends `bytes` after its length as a big-endian `u16`. Every field is shorter than
/// `u16::MAX` bytes: the host by [`MAX_HOST_LEN`] and the path by the form [`Route::path`] writes.
fn push_field(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(bytes);
}

/// Writes text to the end of a byte buffer.
struct Bytes<'a>(&'a mut Vec<u8>);

impl fmt::Write for Bytes<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

/// The bytes a request's signature covers.
///
/// Each variable-length field is preceded by its length, so two different requests never give the
/// same bytes. In order: [`DOMAIN`], the protocol version (big-endian `u16`), the environment id,
/// the host, the method, the path, the body hash, the time and the counter (big-endian `u64`), and
/// the device id. Returns [`AuthError::BadHost`] for a host [`Verifier::new`] would refuse.
pub fn signed_message(request: &Request<'_>, device: DeviceId, time: u64, counter: u64) -> Result<Vec<u8>, AuthError> {
    if !valid_host(request.host) {
        return Err(AuthError::BadHost);
    }
    // A route's path is at most `MAX_PATH_LEN` bytes, so the message fits in one allocation.
    let mut out = Vec::with_capacity(DOMAIN.len() + 2 + 9 + 2 + request.host.len() + 6 + 2 + MAX_PATH_LEN + 32 + 16 + 16);
    out.extend_from_slice(DOMAIN);
    out.extend_from_slice(&request.route.version.to_be_bytes());
    push_field(&mut out, request.environment.id().as_bytes());
    push_field(&mut out, request.host.as_bytes());
    push_field(&mut out, request.route.method().as_str().as_bytes());
    // The path is written in place after a length that is filled in once the path is written.
    let start = out.len();
    out.extend_from_slice(&[0; 2]);
    // Writing to a `Vec` does not fail.
    let _ = request.route.write_path(&mut Bytes(&mut out));
    let path_len = (out.len() - start - 2) as u16;
    out[start..start + 2].copy_from_slice(&path_len.to_be_bytes());
    out.extend_from_slice(&request.body_hash);
    out.extend_from_slice(&time.to_be_bytes());
    out.extend_from_slice(&counter.to_be_bytes());
    out.extend_from_slice(device.as_bytes());
    Ok(out)
}

/// Signs a request as `device` with its key, at `time` with the device's next `counter`.
pub fn sign(key: &SigningKey, device: DeviceId, request: &Request<'_>, time: u64, counter: u64) -> Result<Authorization, AuthError> {
    let message = signed_message(request, device, time, counter)?;
    Ok(Authorization { device, time, counter, signature: key.sign(&message).to_bytes() })
}

impl Authorization {
    /// Reads a header value written by [`Authorization::header_value`].
    ///
    /// Only that exact form is read: the scheme, one space, then `device`, `time`, `counter` and
    /// `signature` in that order, separated by commas with no spaces, each number without leading
    /// zeros and each hexadecimal value in lowercase.
    pub fn parse(value: &str) -> Result<Self, AuthError> {
        if value.len() > MAX_AUTHORIZATION_LEN {
            return Err(AuthError::Malformed);
        }
        let rest = value.strip_prefix(SCHEME).and_then(|r| r.strip_prefix(' ')).ok_or(AuthError::Malformed)?;
        let mut fields = rest.split(',');
        let mut field = |name: &str| fields.next().and_then(|f| f.strip_prefix(name)).and_then(|f| f.strip_prefix('=')).ok_or(AuthError::Malformed);
        let device = field("device")?;
        let time = field("time")?;
        let counter = field("counter")?;
        let signature = field("signature")?;
        if fields.next().is_some() {
            return Err(AuthError::Malformed);
        }
        Ok(Self {
            device: DeviceId::parse(device).map_err(|_| AuthError::Malformed)?,
            time: parse_decimal(time).ok_or(AuthError::Malformed)?,
            counter: parse_decimal(counter).ok_or(AuthError::Malformed)?,
            signature: decode_hex(signature).ok_or(AuthError::Malformed)?,
        })
    }

    /// The header value a request carries.
    pub fn header_value(&self) -> String {
        let mut out = format!("{SCHEME} device={},time={},counter={},signature=", self.device, self.time, self.counter);
        // Writing to a `String` does not fail.
        let _ = write_hex(&mut out, &self.signature);
        out
    }
}

/// The relay's side: the environment and host it serves, and the clock skew it allows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verifier {
    environment: Environment,
    host: String,
    max_skew: u64,
}

impl Verifier {
    /// A verifier for requests to `host` in `environment`, allowing [`MAX_SKEW_SECS`] of skew.
    pub fn new(environment: Environment, host: &str) -> Result<Self, AuthError> {
        if !valid_host(host) {
            return Err(AuthError::BadHost);
        }
        Ok(Self { environment, host: host.to_owned(), max_skew: MAX_SKEW_SECS })
    }

    /// The same verifier allowing `secs` of clock skew instead.
    pub fn with_max_skew(self, secs: u64) -> Self {
        Self { max_skew: secs, ..self }
    }

    /// Checks a request the relay received for `route` with `body`, signed as `auth`, against the
    /// key of `auth.device` from the vault's device list, the relay's time `now` in seconds since
    /// the Unix epoch, and the last counter stored for the device (0 when none is stored).
    ///
    /// The checks run in this order: the body's length ([`check_body_len`]), the signature, the
    /// time and the counter. A request with a bad signature is refused as
    /// [`AuthError::BadSignature`] whatever its time and counter, so a request the device did not
    /// sign learns nothing about the relay's clock or the stored counter. The body's length does
    /// not depend on the device; a relay that answers a device it does not know with an error of
    /// its own calls [`check_body_len`] before it looks the device up. On success the relay stores
    /// `auth.counter` as the device's last counter in the same transaction as the request's
    /// effect.
    pub fn check(&self, route: &Route, body: &[u8], auth: &Authorization, key: &VerifyingKey, now: u64, last_counter: u64) -> Result<(), AuthError> {
        check_body_len(body.len())?;
        let request = Request { environment: self.environment, host: &self.host, route, body_hash: body_hash(body) };
        let message = signed_message(&request, auth.device, auth.time, auth.counter)?;
        key.verify_strict(&message, &Signature::from_bytes(&auth.signature)).map_err(|_| AuthError::BadSignature)?;
        if now.abs_diff(auth.time) > self.max_skew {
            return Err(AuthError::Stale { time: auth.time, now });
        }
        if auth.counter <= last_counter {
            return Err(AuthError::Replayed { counter: auth.counter, last: last_counter });
        }
        Ok(())
    }
}
