//! Secret values. None of them implements `Debug`, `Display`, `Clone` or `Serialize`, and each one
//! clears its memory when it is dropped.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::error::Error;

/// Random bytes behind a PKCE verifier or a `state`. 32 bytes encode to 43 base64url characters,
/// the length RFC 7636 section 4.1 recommends for a verifier.
const RANDOM_BYTES: usize = 32;

/// 32 bytes from the operating system's random source, base64url-encoded without padding.
pub(crate) fn random_token() -> Result<Zeroizing<String>, Error> {
    let mut bytes = Zeroizing::new([0u8; RANDOM_BYTES]);
    getrandom::fill(bytes.as_mut()).map_err(|_| Error::Random)?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_ref())))
}

macro_rules! secret {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        pub struct $name(Zeroizing<String>);

        impl $name {
            pub(crate) fn new(value: Zeroizing<String>) -> Self {
                Self(value)
            }

            /// The value, for the one place that has to send it.
            pub fn expose_secret(&self) -> &str {
                &self.0
            }
        }
    };
}

secret! {
    /// An authorization code from a redirect or a pasted input.
    AuthorizationCode
}

secret! {
    /// A PKCE code verifier (RFC 7636 section 4.1): 43 characters from the unreserved set.
    CodeVerifier
}

secret! {
    /// An access token.
    AccessToken
}

secret! {
    /// A refresh token.
    RefreshToken
}

/// A flow's `state`, compared with a redirect's in constant time.
pub(crate) struct State(Zeroizing<String>);

impl State {
    pub(crate) fn new(value: Zeroizing<String>) -> Self {
        Self(value)
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `other` is this `state`. The comparison takes the same time for every value of the
    /// same length; the length itself is not secret, since every flow's `state` has 43 characters.
    pub(crate) fn matches(&self, other: &str) -> bool {
        bool::from(self.0.as_bytes().ct_eq(other.as_bytes()))
    }
}

/// A string that is cleared when dropped, built from a borrowed one.
pub(crate) fn hidden(value: &str) -> Zeroizing<String> {
    Zeroizing::new(value.to_owned())
}
