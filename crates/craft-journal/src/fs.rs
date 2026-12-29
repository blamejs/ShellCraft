use std::fs::File;
use std::io::{self, BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::num::NonZeroU64;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use crate::{Reader, Writer};

/// The verified segment prefix. The file is positioned at its end.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VerifiedPrefix {
    /// Bytes covered by complete, authenticated records.
    pub bytes: u64,
    /// The sequence immediately after the verified records.
    pub next_sequence: NonZeroU64,
    /// Reading a record reached EOF before it could be verified.
    pub unverified_tail: bool,
}

/// Verifies a stable segment and locates its verified prefix without changing file contents.
/// After a short final read, replay only the verified prefix and continue in a new segment.
/// Verification or I/O errors other than a short final read are returned to the caller.
pub fn scan_tail(file: &mut (impl Read + Seek), stream: [u8; 16], key: &[u8; 32], first: NonZeroU64) -> io::Result<VerifiedPrefix> {
    file.rewind()?;
    let (unverified_tail, bytes, next_sequence) = {
        let mut reader = Reader::new(BufReader::with_capacity(32 * 1024, &mut *file), stream, key, first)?;
        let unverified_tail = loop {
            match reader.read_next() {
                Ok(Some(_)) => {}
                Ok(None) => break false,
                Err(error) if error.kind() == ErrorKind::UnexpectedEof => break true,
                Err(error) => return Err(error),
            }
        };
        (unverified_tail, reader.confirmed_bytes(), reader.next_sequence())
    };
    file.seek(SeekFrom::Start(bytes))?;
    Ok(VerifiedPrefix { bytes, next_sequence, unverified_tail })
}

impl Writer<File> {
    /// Syncs the current segment and creates its successor with the same writer buffers and next
    /// sequence. `next` must name a fresh file in the caller's private segment directory.
    /// If rotation fails, the current file stays with this writer.
    pub fn rotate(&mut self, next: &Path) -> io::Result<()> {
        self.sync()?;
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        self.inner = options.open(next)?;
        Ok(())
    }

    /// Requests a durable flush of the open segment. The worker calls this on its sync schedule
    /// and during a clean close. On macOS this requests `F_FULLFSYNC` from the filesystem.
    /// The caller handles durability of filesystem directory entries for named segments.
    pub fn sync(&mut self) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("journal writer stopped after an I/O error"));
        }
        let result = sync_file(&self.inner);
        self.failed = result.is_err();
        result
    }
}

fn sync_file(file: &File) -> io::Result<()> {
    loop {
        match sync_once(file) {
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

#[cfg(target_os = "macos")]
fn sync_once(file: &File) -> io::Result<()> {
    rustix::fs::fcntl_fullfsync(file).map_err(io::Error::from)
}

#[cfg(not(target_os = "macos"))]
fn sync_once(file: &File) -> io::Result<()> {
    file.sync_all()
}
