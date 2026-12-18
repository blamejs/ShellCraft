//! The byte reader behind every decoder in this crate, and the errors they return.

use std::fmt;

/// Why bytes could not be decoded as an entry, a draft or a signed head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// The bytes end before the record does.
    Truncated,
    /// Bytes follow the end of the record.
    TrailingBytes,
    /// The record's format version is not one this crate reads.
    UnsupportedVersion(u16),
    /// The entry kind is not one this crate reads.
    UnknownKind(u16),
    /// The body is longer than [`crate::MAX_BODY`].
    BodyTooLarge(u32),
    /// The body does not hash to the body hash in the entry's header.
    BodyHashMismatch,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("the record ends early"),
            Self::TrailingBytes => f.write_str("bytes follow the end of the record"),
            Self::UnsupportedVersion(v) => write!(f, "format version {v} is not supported"),
            Self::UnknownKind(k) => write!(f, "entry kind {k} is not known"),
            Self::BodyTooLarge(n) => write!(f, "the body is {n} bytes, more than {} allowed", crate::MAX_BODY),
            Self::BodyHashMismatch => f.write_str("the body does not match the body hash in the header"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Reads big-endian fields from the front of a byte slice.
pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.bytes.len() < n {
            return Err(DecodeError::Truncated);
        }
        let (head, rest) = self.bytes.split_at(n);
        self.bytes = rest;
        Ok(head)
    }

    pub(crate) fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    pub(crate) fn u16(&mut self) -> Result<u16, DecodeError> {
        self.array().map(u16::from_be_bytes)
    }

    pub(crate) fn u32(&mut self) -> Result<u32, DecodeError> {
        self.array().map(u32::from_be_bytes)
    }

    pub(crate) fn u64(&mut self) -> Result<u64, DecodeError> {
        self.array().map(u64::from_be_bytes)
    }

    /// Fails unless every byte has been read.
    pub(crate) fn finish(self) -> Result<(), DecodeError> {
        if self.bytes.is_empty() { Ok(()) } else { Err(DecodeError::TrailingBytes) }
    }
}
