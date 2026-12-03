//! Vault, device and item ids, and the names of stored objects.

use std::fmt;

use crate::text::{decode_hex, write_hex};

/// The length of a vault, device or item id in bytes.
pub const ID_LEN: usize = 16;

/// The length of an object hash in bytes.
pub const HASH_LEN: usize = 32;

/// Text that is not an id or an object hash: the wrong length, or a character other than a
/// lowercase hexadecimal digit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdError;

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not an id: an id is 32 lowercase hexadecimal digits and an object hash is 64")
    }
}

impl std::error::Error for IdError {}

macro_rules! byte_id {
    ($(#[$doc:meta])* $name:ident, $len:expr) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name([u8; $len]);

        impl $name {
            /// The id with these bytes.
            pub const fn from_bytes(bytes: [u8; $len]) -> Self {
                Self(bytes)
            }

            /// The id's bytes.
            pub const fn as_bytes(&self) -> &[u8; $len] {
                &self.0
            }

            /// The id written as lowercase hexadecimal digits, the only text form it has.
            pub fn parse(text: &str) -> Result<Self, IdError> {
                decode_hex(text).map(Self).ok_or(IdError)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write_hex(f, &self.0)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!(stringify!($name), "({})"), self)
            }
        }
    };
}

byte_id!(
    /// A vault: 16 random bytes chosen by the device that creates it.
    VaultId,
    ID_LEN
);

byte_id!(
    /// A device enrolled in a vault: 16 random bytes chosen by the device. The relay looks up the
    /// device's public key by this id in the vault's device list.
    DeviceId,
    ID_LEN
);

byte_id!(
    /// An item in a vault: 16 random bytes, so the id says nothing about the item.
    ItemId,
    ID_LEN
);

byte_id!(
    /// The name of a stored object: the BLAKE3 hash of the sealed object's bytes.
    ObjectHash,
    HASH_LEN
);

impl ObjectHash {
    /// The name of the sealed object `sealed`.
    pub fn of(sealed: &[u8]) -> Self {
        Self(*blake3::hash(sealed).as_bytes())
    }
}
