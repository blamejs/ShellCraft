//! The errors of the sign-in flow. None of them carries a code, a verifier, a `state` or a token.

use std::fmt;

use crate::text::{all_in, is_nqschar};

/// The longest `error` code accepted from an authorization server, in bytes.
const MAX_ERROR_CODE: usize = 128;

/// An `error` value from an authorization server, such as `access_denied` or `invalid_grant`
/// (RFC 6749 sections 4.1.2.1 and 5.2). Only values made of the `NQSCHAR` characters the RFC
/// allows, at most 128 bytes long, are kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorCode(String);

impl ErrorCode {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        all_in(value, MAX_ERROR_CODE, is_nqschar).then(|| Self(value.to_owned()))
    }

    /// The code as the server sent it.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The part of [`crate::Endpoints`] or of a redirect that failed its check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Field {
    /// The authorization endpoint URL.
    AuthorizeUrl,
    /// The token endpoint URL.
    TokenUrl,
    /// The client id.
    ClientId,
    /// A scope.
    Scope,
    /// An extra authorization parameter, or one that would replace a parameter the flow sets.
    ExtraParam,
    /// The redirect URI.
    RedirectUri,
    /// The loopback listener's path.
    Path,
}

/// What went wrong in a sign-in.
///
/// The `Display` text is an English description, and for [`Error::Denied`] and [`Error::Refused`]
/// it holds the server's `error` value. An app that tells the user matches the variant and shows
/// its own translated message.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// A value in the provider data is not usable.
    Invalid(Field),
    /// The operating system's random source failed.
    Random,
    /// The loopback listener could not bind or accept.
    Io(std::io::ErrorKind),
    /// The flow was started with another redirect URI than the listener's.
    RedirectMismatch,
    /// The redirect carried no `state`, so it cannot be tied to this flow.
    MissingState,
    /// The redirect's `state` is not this flow's.
    StateMismatch,
    /// The redirect matched this flow but carried no usable code.
    MissingCode,
    /// The input is not a redirect: too long, with control characters, a repeated parameter, or a
    /// code outside the characters RFC 6749 allows.
    Malformed,
    /// The authorization server answered the request with an error, such as `access_denied`.
    Denied(ErrorCode),
    /// The token endpoint refused the request with an OAuth error, such as `invalid_grant`.
    Refused {
        /// The HTTP status.
        status: u16,
        /// The `error` value.
        code: ErrorCode,
    },
    /// The token endpoint answered with an HTTP status that is not a success and no OAuth error.
    Status(u16),
    /// The token response is not a usable token response.
    BadTokenResponse,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(field) => write!(f, "the provider's {field:?} value is not usable"),
            Self::Random => f.write_str("the system random source failed"),
            Self::Io(kind) => write!(f, "the loopback listener failed: {kind}"),
            Self::RedirectMismatch => f.write_str("the flow was started for another redirect URI"),
            Self::MissingState => f.write_str("the redirect carries no state"),
            Self::StateMismatch => f.write_str("the redirect belongs to another sign-in"),
            Self::MissingCode => f.write_str("the redirect carries no authorization code"),
            Self::Malformed => f.write_str("the input is not a sign-in redirect"),
            Self::Denied(code) => write!(f, "the sign-in was refused: {code}"),
            Self::Refused { status, code } => write!(f, "the token endpoint refused the code ({status}): {code}"),
            Self::Status(status) => write!(f, "the token endpoint answered {status}"),
            Self::BadTokenResponse => f.write_str("the token endpoint's answer is not a token response"),
        }
    }
}

impl std::error::Error for Error {}
