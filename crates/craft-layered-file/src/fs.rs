//! Checked writes: the file is read again and compared with the hash of the last write before
//! every write.

use std::io;
use std::path::Path;

use crate::hash::ContentHash;
use crate::layout::MAX_FILE_BYTES;

/// A file as [`ManagedFileFs::read`] found it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Found {
    /// There is no file at the path.
    Missing,
    /// The file is larger than the limit; it holds this many bytes, at least.
    TooLarge(u64),
    /// The file's bytes.
    Bytes(Vec<u8>),
}

/// The file operations a checked write needs.
pub trait ManagedFileFs {
    /// Reads the file at `path`. A file larger than `limit` bytes returns [`Found::TooLarge`]
    /// without its bytes being read into memory.
    fn read(&self, path: &Path, limit: u64) -> io::Result<Found>;

    /// Replaces the file at `path` with `bytes` atomically: a reader sees the old file or the
    /// new one, never part of either.
    fn replace(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
}

/// What the file must hold for [`write_checked`] to write it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Expect {
    /// No file: the first write.
    Absent,
    /// The content with this hash: the content last written.
    Hash(ContentHash),
}

/// The result of [`write_checked`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WriteOutcome {
    /// The file now holds the new bytes, which have this hash. Keep it for the next write.
    Written(ContentHash),
    /// The file did not hold what was expected, so nothing was written. This is what it held.
    Changed(Found),
}

/// Writes `bytes` to `path` only when the file holds what `expect` says.
///
/// The file is read again first (at most [`MAX_FILE_BYTES`]). When it is missing, larger than
/// the limit, or its hash differs from the expected one, someone changed it outside the program:
/// nothing is written and [`WriteOutcome::Changed`] returns what the file holds. Otherwise the
/// file is replaced atomically. The check cannot see a write by another program that lands
/// between that read and the replacement, which takes one atomic write's time; the replacement
/// overwrites such a write. A change made after the replacement is found by the next write's
/// check.
///
/// `bytes` larger than [`MAX_FILE_BYTES`] return an [`io::ErrorKind::InvalidInput`] error.
pub fn write_checked(fs: &dyn ManagedFileFs, path: &Path, expect: Expect, bytes: &[u8]) -> io::Result<WriteOutcome> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("the content is larger than {MAX_FILE_BYTES} bytes")));
    }
    let found = fs.read(path, MAX_FILE_BYTES as u64)?;
    let unchanged = match (&found, expect) {
        (Found::Missing, Expect::Absent) => true,
        (Found::Bytes(b), Expect::Hash(h)) => ContentHash::of(b) == h,
        _ => false,
    };
    if !unchanged {
        return Ok(WriteOutcome::Changed(found));
    }
    fs.replace(path, bytes)?;
    Ok(WriteOutcome::Written(ContentHash::of(bytes)))
}

/// The real file system: reads with a size check first, and replaces files through
/// `craft-atomic`, which writes a temporary file beside the target and renames it over the
/// target. Not built for `wasm32`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default)]
pub struct RealFs;

#[cfg(not(target_arch = "wasm32"))]
impl ManagedFileFs for RealFs {
    fn read(&self, path: &Path, limit: u64) -> io::Result<Found> {
        use std::io::Read as _;
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Found::Missing),
            Err(e) => return Err(e),
        };
        let len = file.metadata()?.len();
        if len > limit {
            return Ok(Found::TooLarge(len));
        }
        let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
        file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Ok(Found::TooLarge(bytes.len() as u64));
        }
        Ok(Found::Bytes(bytes))
    }

    fn replace(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        craft_atomic::atomic_write(path, bytes)
    }
}
