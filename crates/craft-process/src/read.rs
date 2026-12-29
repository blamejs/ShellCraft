//! Bounded reads of regular files.

use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

/// Why [`read_capped`] read nothing.
#[derive(Debug)]
#[non_exhaustive]
pub enum ReadError {
    /// The path names a folder, a FIFO, a device or a socket, not a regular file.
    NotRegular,
    /// The file holds more than the limit.
    TooLarge { limit: u64 },
    /// The system could not open or read the file.
    Io(io::Error),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::NotRegular => f.write_str("not a regular file"),
            ReadError::TooLarge { limit } => write!(f, "the file holds more than {limit} bytes"),
            ReadError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ReadError::Io(e) => Some(e),
            _ => None,
        }
    }
}

/// Reads a whole regular file of at most `max` bytes. A symbolic link to a regular file is
/// followed.
///
/// The limit applies to the bytes read as well as to the size the file reports, so a file that
/// grows while it is read, or that reports a smaller size than it holds, still stops at `max`. A
/// read that reaches the end of the file before `max` returns what it read. On Unix
/// the file is opened without blocking, so a path that is replaced by a FIFO between the type
/// check and the open does not hang the read.
pub fn read_capped(path: &Path, max: u64) -> Result<Vec<u8>, ReadError> {
    if !std::fs::metadata(path).map_err(ReadError::Io)?.is_file() {
        return Err(ReadError::NotRegular);
    }
    let mut file = open(path).map_err(ReadError::Io)?;
    let metadata = file.metadata().map_err(ReadError::Io)?;
    if !metadata.is_file() {
        return Err(ReadError::NotRegular);
    }
    if metadata.len() > max {
        return Err(ReadError::TooLarge { limit: max });
    }
    // Use the size hint with a bounded initial allocation.
    let initial_capacity = usize::try_from(metadata.len().min(64 * 1024)).unwrap_or_default();
    let mut bytes = Vec::with_capacity(initial_capacity);
    (&mut file).take(max).read_to_end(&mut bytes).map_err(ReadError::Io)?;
    // The read stopped before the limit at the end of the file: the file fit.
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) < max {
        return Ok(bytes);
    }
    // One byte past the limit says whether the file held more. It is read on its own, so a
    // limit of `u64::MAX` does not overflow.
    let mut probe = [0u8; 1];
    loop {
        match file.read(&mut probe) {
            Ok(0) => return Ok(bytes),
            Ok(_) => return Err(ReadError::TooLarge { limit: max }),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(ReadError::Io(e)),
        }
    }
}

#[cfg(unix)]
fn open(path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags};
    let fd = rustix::fs::open(path, OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty())?;
    Ok(File::from(fd))
}

#[cfg(not(unix))]
fn open(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn the_open_does_not_wait_for_a_fifo_writer() {
        let dir = std::env::temp_dir().join(format!("craft-process-read-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("fifo");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        // The type check before the open is skipped here, as when the path is swapped for a FIFO
        // after it; a blocking open would wait here for a writer that never comes.
        let file = super::open(&fifo).unwrap();
        assert!(!file.metadata().unwrap().is_file());
        let _ = std::fs::remove_dir_all(dir);
    }
}
