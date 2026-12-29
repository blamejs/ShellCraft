//! Identifiers of providers, accounts and meters.

use std::borrow::Borrow;
use std::fmt;
use std::sync::Arc;

/// The longest identifier, in bytes, that [`ProviderId::new`], [`AccountId::new`],
/// [`MeterId::new`] and [`IdentityKey::new`](crate::IdentityKey::new) accept.
pub const MAX_ID_LEN: usize = 256;

/// Why a string was refused as an identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdError {
    /// The string is empty.
    Empty,
    /// The string is longer than [`MAX_ID_LEN`] bytes.
    TooLong {
        /// The string's length in bytes.
        len: usize,
    },
    /// The string holds a control character.
    Control,
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the identifier is empty"),
            Self::TooLong { len } => write!(f, "the identifier is {len} bytes long; the limit is {MAX_ID_LEN}"),
            Self::Control => f.write_str("the identifier holds a control character"),
        }
    }
}

impl std::error::Error for IdError {}

/// Checks that `value` is non-empty, at most [`MAX_ID_LEN`] bytes long and free of control
/// characters.
pub(crate) fn check(value: &str) -> Result<(), IdError> {
    if value.is_empty() {
        return Err(IdError::Empty);
    }
    if value.len() > MAX_ID_LEN {
        return Err(IdError::TooLong { len: value.len() });
    }
    if value.chars().any(char::is_control) {
        return Err(IdError::Control);
    }
    Ok(())
}

macro_rules! id_type {
    ($(#[$doc:meta])* $name:ident, $storage:ty) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name($storage);

        impl $name {
            /// The identifier `value`, or why it was refused.
            pub fn new(value: &str) -> Result<Self, IdError> {
                check(value)?;
                Ok(Self(value.into()))
            }

            /// The identifier as text.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }
    };
}

id_type!(
    /// A provider entry's id, chosen by the app that keeps the provider entries.
    ProviderId,
    Box<str>
);

id_type!(
    /// An account's id, chosen by the app when the account is added. It never changes, so it can
    /// be stored with conversations and settings that refer to the account.
    AccountId,
    Box<str>
);

id_type!(
    /// The id of one meter a provider counts an account's use against, for example a short usage
    /// window or a weekly window. The provider's meter table names them.
    MeterId,
    Arc<str>
);
