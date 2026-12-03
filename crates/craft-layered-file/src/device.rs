//! Device ids, the only name a section marker holds.

use std::fmt;

/// The most bytes a [`DeviceId`] holds.
pub const MAX_DEVICE_ID_BYTES: usize = 64;

/// The id of one device, as its section markers write it: 1 to 64 ASCII letters, digits, `-` or
/// `_`, compared exactly.
///
/// Pass the device's random id. Every device that receives the file can read the id, so a host
/// name or the user's name for the device does not belong here.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId(String);

/// Why [`DeviceId::parse`] refused a text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DeviceIdError {
    /// The text is empty.
    Empty,
    /// The text is longer than [`MAX_DEVICE_ID_BYTES`].
    TooLong,
    /// The text holds a character other than an ASCII letter, a digit, `-` or `_`.
    Character(char),
}

impl DeviceId {
    /// Reads a device id.
    pub fn parse(text: &str) -> Result<Self, DeviceIdError> {
        if text.is_empty() {
            return Err(DeviceIdError::Empty);
        }
        if text.len() > MAX_DEVICE_ID_BYTES {
            return Err(DeviceIdError::TooLong);
        }
        if let Some(c) = text.chars().find(|c| !(c.is_ascii_alphanumeric() || *c == '-' || *c == '_')) {
            return Err(DeviceIdError::Character(c));
        }
        Ok(Self(text.to_owned()))
    }

    /// The id as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for DeviceIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the device id is empty"),
            Self::TooLong => write!(f, "the device id is longer than {MAX_DEVICE_ID_BYTES} bytes"),
            Self::Character(c) => write!(f, "the device id holds {c:?}; only ASCII letters, digits, `-` and `_` are allowed"),
        }
    }
}

impl std::error::Error for DeviceIdError {}
