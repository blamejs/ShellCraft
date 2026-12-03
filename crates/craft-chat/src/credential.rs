//! [`CredentialHandle`], [`Token`] and [`CredentialSource`]: how a call gets the credential it
//! is sent with.
//!
//! A [`Request`](crate::Request) names its credential by handle. The transport asks a
//! [`CredentialSource`] for the token right before it sends the call, so the token is never part
//! of the request, and a token that was renewed between two calls is picked up by the next one.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use crate::error::CallError;

/// Names the credential a call is sent with. It carries no secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CredentialHandle(u64);

impl CredentialHandle {
    /// The handle with the caller's number `id`.
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// The caller's number for this handle.
    pub const fn id(self) -> u64 {
        self.0
    }
}

/// A credential's secret value, such as an access token or an API key. Its `Debug` output does
/// not show the value.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    /// A token holding `value`.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The secret value, for the adapter that writes it into a request header.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(..)")
    }
}

/// A future that is `Send`, boxed so that it can be returned from a trait object.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Hands out the token for a credential handle.
pub trait CredentialSource: Send + Sync {
    /// The current token for `handle`. A handle with no usable credential returns
    /// [`CallError::Unauthorized`].
    fn token(&self, handle: CredentialHandle) -> BoxFuture<'_, Result<Token, CallError>>;
}
