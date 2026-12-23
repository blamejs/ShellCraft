//! Lists of records in one body: each record is its length as a big-endian `u32`, then its bytes.
//!
//! An append request's body is a list of entries, and so is a read's reply. The heads and the
//! device list replies are lists too ([`crate::Reply::body`]).

use std::fmt;

/// The longest record [`split`] reads, in bytes.
pub const MAX_RECORD_LEN: usize = 1 << 20;

/// A body that is not a list of records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// The body holds more records than allowed.
    TooMany,
    /// A record's length is 0 or more than [`MAX_RECORD_LEN`], or runs past the end of the body.
    BadLength,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::TooMany => f.write_str("the body holds too many records"),
            FrameError::BadLength => f.write_str("a record's length is 0, too long, or past the end of the body"),
        }
    }
}

impl std::error::Error for FrameError {}

/// The records of `body`, at most `max_records`. An empty body is an empty list.
///
/// Every record is 1 to [`MAX_RECORD_LEN`] bytes, and the last one ends at the end of the body.
/// The records borrow from `body`; the one allocation holds at most `max_records` slices.
pub fn split(body: &[u8], max_records: usize) -> Result<Vec<&[u8]>, FrameError> {
    let mut records = Vec::new();
    let mut rest = body;
    while let Some((len, tail)) = rest.split_first_chunk::<4>() {
        let len = usize::try_from(u32::from_be_bytes(*len)).map_err(|_| FrameError::BadLength)?;
        if len == 0 || len > MAX_RECORD_LEN || len > tail.len() {
            return Err(FrameError::BadLength);
        }
        if records.len() == max_records {
            return Err(FrameError::TooMany);
        }
        let (record, tail) = tail.split_at(len);
        records.push(record);
        rest = tail;
    }
    if !rest.is_empty() {
        return Err(FrameError::BadLength);
    }
    Ok(records)
}

/// Appends `record` to `out` as one record of a list. A record longer than `u32::MAX` bytes is
/// cut at that length; [`split`] refuses any record longer than [`MAX_RECORD_LEN`].
pub fn push(out: &mut Vec<u8>, record: &[u8]) {
    let len = u32::try_from(record.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&record[..len as usize]);
}

/// `records` as one list.
pub fn join<'a>(records: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    for record in records {
        push(&mut out, record);
    }
    out
}
