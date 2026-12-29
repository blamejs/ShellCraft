//! Checked writes: the file is read again and compared with the hash of the last write before
//! every write.

#[cfg(not(target_arch = "wasm32"))]
use std::borrow::Cow;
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

    /// Creates the file at `path` with `bytes`, which a reader sees whole or not at all. When a
    /// file exists at `path`, including one created while this call runs, it is left as it is
    /// and the call fails with [`io::ErrorKind::AlreadyExists`].
    fn create_new(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;

    /// Replaces the file at `path` with `bytes` atomically: a reader sees the old file or the
    /// new one, never part of either. The file is read again as late as the implementation can
    /// before the replacement (at most [`MAX_FILE_BYTES`]); when its hash is no longer
    /// `expected`, the file is left as it is and the call returns what it holds. `None` means
    /// the file was replaced.
    fn replace(&self, path: &Path, bytes: &[u8], expected: ContentHash) -> io::Result<Option<Found>>;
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
/// nothing is written and [`WriteOutcome::Changed`] returns what the file holds.
///
/// With [`Expect::Absent`], the file is created with [`ManagedFileFs::create_new`], so a file
/// another program creates in the meantime is kept and returned as [`WriteOutcome::Changed`].
/// [`WriteOutcome::Changed`] with [`Found::Missing`] then means that the path changed during the
/// write but holds no file, for example because its symbolic link was removed or names another
/// missing file; the first write can be tried again.
/// With [`Expect::Hash`], the file is replaced with [`ManagedFileFs::replace`], which checks the
/// hash once more just before the replacement. A write by another program that lands between
/// that last check and the replacement is overwritten. A change made after the replacement is
/// found by the next write's check.
///
/// `bytes` larger than [`MAX_FILE_BYTES`] return an [`io::ErrorKind::InvalidInput`] error.
pub fn write_checked(fs: &dyn ManagedFileFs, path: &Path, expect: Expect, bytes: &[u8]) -> io::Result<WriteOutcome> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("the content is larger than {MAX_FILE_BYTES} bytes")));
    }
    let found = fs.read(path, MAX_FILE_BYTES as u64)?;
    match (&found, expect) {
        (Found::Missing, Expect::Absent) => match fs.create_new(path, bytes) {
            Ok(()) => Ok(WriteOutcome::Written(ContentHash::of(bytes))),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(WriteOutcome::Changed(fs.read(path, MAX_FILE_BYTES as u64)?)),
            Err(e) => Err(e),
        },
        (Found::Bytes(b), Expect::Hash(h)) if ContentHash::of(b) == h => {
            // The replacement checks the file again and may need another full copy of its bytes.
            drop(found);
            match fs.replace(path, bytes, h)? {
                None => Ok(WriteOutcome::Written(ContentHash::of(bytes))),
                Some(now) => Ok(WriteOutcome::Changed(now)),
            }
        }
        _ => Ok(WriteOutcome::Changed(found)),
    }
}

/// The real file system: reads with a size check first, and fails with
/// [`io::ErrorKind::InvalidInput`] on a path that is not a regular file (a folder, including a
/// folder path that ends in a separator, a FIFO or a device such as `NUL` on Windows). It opens
/// a FIFO without waiting for a writer. A read returns [`Found::Missing`] when no file exists at
/// the path, which includes a symbolic link that names a missing file. A first write through such
/// a link creates the file that the link names and keeps the link; when the folder of that file
/// does not exist, the write fails with an [`io::Error`]. It writes files through
/// `craft-atomic`, which writes a temporary file beside the target. A new file is linked into
/// place, which fails when a file already exists there. A replacement checks the target's hash
/// after the temporary file is written and flushed, before each attempt to rename it over the
/// target ([`RealFs::replace_on`]). Not built for `wasm32`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default)]
pub struct RealFs;

#[cfg(not(target_arch = "wasm32"))]
impl RealFs {
    /// Creates `path` with `bytes` through `atomic`, as [`ManagedFileFs::create_new`] does with
    /// `craft_atomic::RealFs`. The temporary file is linked into place. On a volume without hard
    /// links (FAT and exFAT, for example) nothing is created and the call fails with
    /// [`io::ErrorKind::Unsupported`], also when the system denies the link with `EPERM`, the
    /// error Unix gives for such a volume. When the link fails for another reason, the call
    /// fails with that error. When `path` is a symbolic link to a missing file, it must still name
    /// that file just before the temporary file is linked into place. When the link was replaced,
    /// removed or names another file by then, nothing is created and the call fails with
    /// [`io::ErrorKind::AlreadyExists`]. When the links form a loop by then, it fails with
    /// [`io::ErrorKind::InvalidInput`].
    pub fn create_new_on(atomic: &dyn craft_atomic::AtomicFs, path: &Path, bytes: &[u8]) -> io::Result<()> {
        craft_atomic::write_new_custom(&Guarded::new(atomic, path, None), path, bytes)
    }

    /// Replaces `path` with `bytes` through `atomic`, as [`ManagedFileFs::replace`] does with
    /// `craft_atomic::RealFs` and `RenameRetry::platform()`. Before each attempt to rename the
    /// temporary file, the file about to be replaced is read again and its hash compared with
    /// `expected`. When `path` is a symbolic link, it must also still name that file; when it
    /// names another one by then, nothing is replaced and the call returns what that one holds.
    pub fn replace_on(
        atomic: &dyn craft_atomic::AtomicFs,
        retry: craft_atomic::RenameRetry,
        path: &Path,
        bytes: &[u8],
        expected: ContentHash,
    ) -> io::Result<Option<Found>> {
        let guarded = Guarded::new(atomic, path, Some(expected));
        let written = craft_atomic::atomic_write_custom(&guarded, retry, path, bytes);
        match guarded.changed.into_inner() {
            Some(found) => Ok(Some(found)),
            None => written.map(|()| None),
        }
    }
}

/// The `AtomicFs` of a checked write. It refuses to create a file directly, so `craft-atomic`
/// cannot fall back to copying the temporary file into a new target when linking it fails
/// (temporary files are still created through `create_new_keeping`), and it checks the target
/// before each rename and before it links a new file into place.
#[cfg(not(target_arch = "wasm32"))]
struct Guarded<'a> {
    inner: &'a dyn craft_atomic::AtomicFs,
    /// The caller's path, which can be a symbolic link to the file being written.
    path: &'a Path,
    /// Why linking the temporary file into place failed.
    link_error: std::cell::RefCell<Option<io::Error>>,
    /// The hash the file must still have, for a replacement.
    expected: Option<ContentHash>,
    /// What the path held when it was not what the caller expected.
    changed: std::cell::RefCell<Option<Found>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl<'a> Guarded<'a> {
    fn new(inner: &'a dyn craft_atomic::AtomicFs, path: &'a Path, expected: Option<ContentHash>) -> Self {
        Self { inner, path, link_error: None.into(), expected, changed: None.into() }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl craft_atomic::AtomicFs for Guarded<'_> {
    fn create_new(&self, _: &Path, _: craft_atomic::NewFilePermissions) -> io::Result<std::fs::File> {
        Err(match self.link_error.take() {
            Some(e) if no_hard_links(&e) => {
                io::Error::new(io::ErrorKind::Unsupported, format!("the volume or the system does not allow linking a new file into place ({e})"))
            }
            Some(e) => e,
            None => io::ErrorKind::Unsupported.into(),
        })
    }

    fn create_new_keeping(
        &self,
        path: &Path,
        permissions: craft_atomic::NewFilePermissions,
        keep: Option<&std::fs::Metadata>,
    ) -> io::Result<std::fs::File> {
        self.inner.create_new_keeping(path, permissions, keep)
    }

    fn sync(&self, file: &std::fs::File) -> io::Result<()> {
        self.inner.sync(file)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        if let Some(expected) = self.expected {
            let same_file = link_target(self.path)?.as_ref() == to;
            let found = RealFs.read(self.path, MAX_FILE_BYTES as u64)?;
            if !same_file || !matches!(&found, Found::Bytes(b) if ContentHash::of(b) == expected) {
                *self.changed.borrow_mut() = Some(found);
                return Err(io::Error::other("the file changed before it was replaced"));
            }
        }
        self.inner.rename(from, to)
    }

    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        let linked = match link_target(self.path) {
            Ok(target) if target.as_ref() == to => self.inner.hard_link(from, to),
            Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
            Err(e) => Err(e),
        };
        linked.map_err(|e| {
            let kind = e.kind();
            *self.link_error.borrow_mut() = Some(e);
            kind.into()
        })
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        self.inner.remove(path)
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        self.inner.sync_dir(dir)
    }

    fn set_permissions(&self, file: &std::fs::File, perms: std::fs::Permissions) -> io::Result<()> {
        self.inner.set_permissions(file, perms)
    }

    #[cfg(unix)]
    fn set_group(&self, file: &std::fs::File, gid: u32) -> io::Result<()> {
        self.inner.set_group(file, gid)
    }
}

/// Whether linking a file failed as it does on a volume without hard links. Unix reports that as
/// `EPERM` or `ENOTSUP`, and Windows as `ERROR_INVALID_FUNCTION` or `ERROR_NOT_SUPPORTED`. A
/// sandbox that denies the call also gives `EPERM`; the two cannot be told apart.
#[cfg(not(target_arch = "wasm32"))]
fn no_hard_links(e: &io::Error) -> bool {
    #[cfg(unix)]
    let codes = [libc::EPERM, libc::ENOTSUP];
    #[cfg(not(unix))]
    let codes = [1, 50];
    e.kind() == io::ErrorKind::Unsupported || e.raw_os_error().is_some_and(|code| codes.contains(&code))
}

/// The file `path` names after its symbolic links are followed, spelled as `craft-atomic` spells
/// the file it replaces: `path` itself when it is not a link.
#[cfg(not(target_arch = "wasm32"))]
fn link_target(path: &Path) -> io::Result<Cow<'_, Path>> {
    let is_link = |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink());
    let mut target = Cow::Borrowed(path);
    // `craft-atomic` follows at most this many links.
    for _ in 0..40 {
        if !is_link(&target) {
            return Ok(target);
        }
        let next = match std::fs::read_link(&target) {
            Ok(next) => next,
            // Another program removed or replaced the link after the check above: look again.
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidInput) || !is_link(&target) => continue,
            Err(e) => return Err(e),
        };
        target = Cow::Owned(target.parent().map(|dir| dir.join(&next)).unwrap_or(next));
    }
    Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{}: too many levels of symbolic links", path.display())))
}

#[cfg(not(target_arch = "wasm32"))]
impl ManagedFileFs for RealFs {
    fn read(&self, path: &Path, limit: u64) -> io::Result<Found> {
        use std::io::Read as _;
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        // A FIFO at the path must not hold the open until another program opens it for writing.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
        let file = match options.open(path) {
            Ok(file) => file,
            // Windows refuses to open a folder (PermissionDenied, or NotFound for a path ending in
            // a separator), so the path's own metadata decides between a folder and no file.
            Err(e) => {
                return match std::fs::metadata(path) {
                    Ok(m) if m.is_file() => Err(e),
                    Ok(_) => Err(not_regular(path)),
                    Err(m) if m.kind() == io::ErrorKind::NotFound && e.kind() == io::ErrorKind::NotFound => Ok(Found::Missing),
                    Err(_) => Err(e),
                };
            }
        };
        // A Windows device such as `NUL` opens, but its handle has no file metadata.
        let metadata = match file.metadata() {
            Ok(m) => m,
            Err(e) => {
                return match std::fs::metadata(path) {
                    Ok(m) if m.is_file() => Err(e),
                    _ => Err(not_regular(path)),
                };
            }
        };
        if !metadata.is_file() {
            return Err(not_regular(path));
        }
        let len = metadata.len();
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

    fn create_new(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        Self::create_new_on(&craft_atomic::RealFs, path, bytes)
    }

    fn replace(&self, path: &Path, bytes: &[u8], expected: ContentHash) -> io::Result<Option<Found>> {
        Self::replace_on(&craft_atomic::RealFs, craft_atomic::RenameRetry::platform(), path, bytes, expected)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn not_regular(path: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a regular file", path.display()))
}
