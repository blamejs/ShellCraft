//! [`MeterId`] and [`Shape`]: one limit a provider counts calls against.
//!
//! A meter is one window or bucket of a provider's limits, for example a five-hour window, a
//! weekly window, or a weekly window for one class of models. Which meters exist, and which ones
//! a call on a given model draws on, is provider data that each adapter holds.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The longest [`MeterId`], in bytes.
pub const MAX_METER_ID_LEN: usize = 64;

/// The name of a meter, as the adapter for its provider names it.
///
/// A name is 1 to [`MAX_METER_ID_LEN`] bytes of ASCII letters, digits, `_`, `-`, `.` and `:`.
/// Letter case is kept, and two names that differ only in case are different meters.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct MeterId(Box<str>);

impl MeterId {
    /// Checks `name` and makes it a meter name.
    pub fn new(name: impl Into<String>) -> Result<Self, MeterIdError> {
        let name = name.into();
        if name.is_empty() {
            return Err(MeterIdError::Empty);
        }
        if name.len() > MAX_METER_ID_LEN {
            return Err(MeterIdError::TooLong { len: name.len() });
        }
        if let Some((at, ch)) = name.char_indices().find(|&(_, c)| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))) {
            return Err(MeterIdError::Character { at, ch });
        }
        Ok(Self(name.into_boxed_str()))
    }

    /// The name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for MeterId {
    type Error = MeterIdError;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        Self::new(name)
    }
}

impl Serialize for MeterId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl From<MeterId> for String {
    fn from(id: MeterId) -> Self {
        id.0.into_string()
    }
}

impl fmt::Display for MeterId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why a name cannot be a [`MeterId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeterIdError {
    /// The name is empty.
    Empty,
    /// The name is longer than [`MAX_METER_ID_LEN`] bytes.
    TooLong {
        /// Its length in bytes.
        len: usize,
    },
    /// The name holds a character other than ASCII letters, digits, `_`, `-`, `.` and `:`.
    Character {
        /// The byte offset of the first such character.
        at: usize,
        /// The character.
        ch: char,
    },
}

impl fmt::Display for MeterIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("a meter name is empty"),
            Self::TooLong { len } => write!(f, "a meter name is {len} bytes long, more than {MAX_METER_ID_LEN}"),
            Self::Character { at, ch } => write!(f, "a meter name holds {ch:?} at byte {at}"),
        }
    }
}

impl std::error::Error for MeterIdError {}

/// How a meter refills.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    /// A window that refills all at once at its reset time.
    Fixed,
    /// A bucket that refills continuously.
    Bucket,
}
