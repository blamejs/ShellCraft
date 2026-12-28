use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use craft_layered_file::{
    Assessment, Choice, ContentHash, Expect, Found, ManagedFileFs, RealFs, Resolution, Scope, WriteOutcome, assess, compose, write_checked,
};

use crate::{device, md};

/// An in-memory tree. A test changes a file between a read and the write that follows it with
/// `set`, as another program would.
#[derive(Default)]
struct MemFs {
    files: RefCell<HashMap<PathBuf, Vec<u8>>>,
    writes: RefCell<usize>,
}

impl MemFs {
    fn get(&self, path: &str) -> Option<Vec<u8>> {
        self.files.borrow().get(Path::new(path)).cloned()
    }

    fn set(&self, path: &str, bytes: &[u8]) {
        self.files.borrow_mut().insert(path.into(), bytes.to_vec());
    }
}

impl ManagedFileFs for MemFs {
    fn read(&self, path: &Path, limit: u64) -> io::Result<Found> {
        Ok(match self.files.borrow().get(path) {
            None => Found::Missing,
            Some(b) if b.len() as u64 > limit => Found::TooLarge(b.len() as u64),
            Some(b) => Found::Bytes(b.clone()),
        })
    }

    fn create_new(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        if self.files.borrow().contains_key(path) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        *self.writes.borrow_mut() += 1;
        self.files.borrow_mut().insert(path.into(), bytes.to_vec());
        Ok(())
    }

    fn replace(&self, path: &Path, bytes: &[u8], expected: ContentHash) -> io::Result<Option<Found>> {
        let found = self.read(path, u64::MAX)?;
        if !matches!(&found, Found::Bytes(b) if ContentHash::of(b) == expected) {
            return Ok(Some(found));
        }
        *self.writes.borrow_mut() += 1;
        self.files.borrow_mut().insert(path.into(), bytes.to_vec());
        Ok(None)
    }
}

/// A file system whose first read returns what `inner` holds and then has another program
/// write `edit` to the path, as an editor saving right after the check would.
struct EditAfterRead<'a, F> {
    inner: &'a F,
    edit: RefCell<Option<Vec<u8>>>,
    write: &'a dyn Fn(&Path, &[u8]),
}

impl<F: ManagedFileFs> ManagedFileFs for EditAfterRead<'_, F> {
    fn read(&self, path: &Path, limit: u64) -> io::Result<Found> {
        let found = self.inner.read(path, limit)?;
        if let Some(edit) = self.edit.borrow_mut().take() {
            (self.write)(path, &edit);
        }
        Ok(found)
    }

    fn create_new(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.inner.create_new(path, bytes)
    }

    fn replace(&self, path: &Path, bytes: &[u8], expected: ContentHash) -> io::Result<Option<Found>> {
        self.inner.replace(path, bytes, expected)
    }
}

const P: &str = "/home/u/rules.md";

#[test]
fn a_write_goes_ahead_only_over_the_last_written_content() {
    let fs = MemFs::default();
    let WriteOutcome::Written(h1) = write_checked(&fs, Path::new(P), Expect::Absent, b"one\n").unwrap() else { panic!("first write refused") };
    assert_eq!(h1, ContentHash::of(b"one\n"));
    let WriteOutcome::Written(h2) = write_checked(&fs, Path::new(P), Expect::Hash(h1), b"two\n").unwrap() else { panic!("second write refused") };
    assert_eq!(fs.get(P).as_deref(), Some(&b"two\n"[..]));
    // The first hash no longer matches the file.
    assert_eq!(write_checked(&fs, Path::new(P), Expect::Hash(h1), b"three\n").unwrap(), WriteOutcome::Changed(Found::Bytes(b"two\n".to_vec())));
    assert!(matches!(write_checked(&fs, Path::new(P), Expect::Hash(h2), b"three\n").unwrap(), WriteOutcome::Written(_)));
}

#[test]
fn an_outside_edit_a_deletion_or_a_new_file_stops_the_write() {
    let fs = MemFs::default();
    let h = ContentHash::of(b"ours\n");
    fs.set(P, b"edited\n");
    assert_eq!(write_checked(&fs, Path::new(P), Expect::Hash(h), b"new\n").unwrap(), WriteOutcome::Changed(Found::Bytes(b"edited\n".to_vec())));
    assert_eq!(fs.get(P).as_deref(), Some(&b"edited\n"[..]));
    assert_eq!(write_checked(&fs, Path::new(P), Expect::Absent, b"new\n").unwrap(), WriteOutcome::Changed(Found::Bytes(b"edited\n".to_vec())));
    fs.files.borrow_mut().clear();
    assert_eq!(write_checked(&fs, Path::new(P), Expect::Hash(h), b"new\n").unwrap(), WriteOutcome::Changed(Found::Missing));
    assert_eq!(fs.get(P), None);
    assert_eq!(*fs.writes.borrow(), 0);
}

#[test]
fn an_edit_landing_after_the_review_ends_in_a_new_conflict_and_is_kept() {
    let (m, me) = (md(), device("me"));
    let fs = MemFs::default();
    let written = compose(Scope::Synced, "v1\n", "", &me, &m).unwrap();
    let WriteOutcome::Written(_) = write_checked(&fs, Path::new(P), Expect::Absent, written.as_bytes()).unwrap() else { panic!("refused") };

    // An editor changes the file, and the item changes on another device.
    fs.set(P, b"local\n");
    let disk = String::from_utf8(fs.get(P).unwrap()).unwrap();
    let Assessment::Review(conflict) = assess(&written, Some(&disk), "remote\n", Some(device("other"))) else { panic!("no review") };
    let Ok(Resolution::Write(text)) = conflict.resolve(Choice::TakeTheirs, Scope::Synced, &me, &m) else { panic!("no write") };

    // While the user chose, the editor saved again.
    fs.set(P, b"local, saved again\n");
    let outcome = write_checked(&fs, Path::new(P), conflict.expect(), text.as_bytes()).unwrap();
    let WriteOutcome::Changed(Found::Bytes(now)) = outcome else { panic!("overwrote the second save: {outcome:?}") };
    assert_eq!(fs.get(P).as_deref(), Some(&b"local, saved again\n"[..]));
    let now = String::from_utf8(now).unwrap();
    assert!(matches!(assess(&written, Some(&now), "remote\n", None), Assessment::Review(_)));
}

#[test]
fn a_read_reports_a_large_file_without_its_bytes() {
    let fs = MemFs::default();
    fs.set(P, &vec![b'x'; craft_layered_file::MAX_FILE_BYTES + 1]);
    let outcome = write_checked(&fs, Path::new(P), Expect::Absent, b"x").unwrap();
    assert!(matches!(outcome, WriteOutcome::Changed(Found::TooLarge(n)) if n > craft_layered_file::MAX_FILE_BYTES as u64));
    let err = write_checked(&fs, Path::new(P), Expect::Absent, &vec![b'x'; craft_layered_file::MAX_FILE_BYTES + 1]).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
}

/// A folder under the system's temporary folder, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    #[cfg(test)]
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("craft-layered-file-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_real_file_system_checks_before_it_replaces() {
    let dir = TempDir::new("real");
    let path = dir.0.join("rules.md");
    assert_eq!(RealFs.read(&path, 10).unwrap(), Found::Missing);
    let WriteOutcome::Written(h) = write_checked(&RealFs, &path, Expect::Absent, b"one\n").unwrap() else { panic!("refused") };
    std::fs::write(&path, b"edited\n").unwrap();
    assert_eq!(write_checked(&RealFs, &path, Expect::Hash(h), b"two\n").unwrap(), WriteOutcome::Changed(Found::Bytes(b"edited\n".to_vec())));
    assert_eq!(std::fs::read(&path).unwrap(), b"edited\n");
    assert_eq!(RealFs.read(&path, 3).unwrap(), Found::TooLarge(7));
    let h = ContentHash::of(b"edited\n");
    assert!(matches!(write_checked(&RealFs, &path, Expect::Hash(h), b"two\n").unwrap(), WriteOutcome::Written(_)));
    assert_eq!(std::fs::read(&path).unwrap(), b"two\n");
}

#[test]
fn a_file_created_after_the_check_is_kept() {
    let mem = MemFs::default();
    let set = |path: &Path, bytes: &[u8]| {
        mem.files.borrow_mut().insert(path.into(), bytes.to_vec());
    };
    let fs = EditAfterRead { inner: &mem, edit: RefCell::new(Some(b"created by editor\n".to_vec())), write: &set };
    let outcome = write_checked(&fs, Path::new(P), Expect::Absent, b"ours\n").unwrap();
    assert_eq!(outcome, WriteOutcome::Changed(Found::Bytes(b"created by editor\n".to_vec())));
    assert_eq!(mem.get(P).as_deref(), Some(&b"created by editor\n"[..]));

    let dir = TempDir::new("create-race");
    let path = dir.0.join("rules.md");
    let write = |path: &Path, bytes: &[u8]| std::fs::write(path, bytes).unwrap();
    let fs = EditAfterRead { inner: &RealFs, edit: RefCell::new(Some(b"created by editor\n".to_vec())), write: &write };
    let outcome = write_checked(&fs, &path, Expect::Absent, b"ours\n").unwrap();
    assert_eq!(outcome, WriteOutcome::Changed(Found::Bytes(b"created by editor\n".to_vec())));
    assert_eq!(std::fs::read(&path).unwrap(), b"created by editor\n");
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1, "a temporary file was left behind");
}

/// `craft_atomic::RealFs` with another program at work during a write.
struct Busy<'a> {
    /// Runs when the temporary file is flushed.
    on_sync: &'a dyn Fn(),
    /// Runs before each rename, which fails when it does.
    on_rename: &'a dyn Fn() -> io::Result<()>,
    /// The error every hard link fails with.
    link: Option<&'a dyn Fn() -> io::Error>,
}

impl Default for Busy<'_> {
    fn default() -> Self {
        Self { on_sync: &|| (), on_rename: &|| Ok(()), link: None }
    }
}

impl craft_atomic::AtomicFs for Busy<'_> {
    fn create_new(&self, path: &Path, permissions: craft_atomic::NewFilePermissions) -> io::Result<std::fs::File> {
        craft_atomic::RealFs.create_new(path, permissions)
    }

    fn sync(&self, file: &std::fs::File) -> io::Result<()> {
        craft_atomic::RealFs.sync(file)?;
        (self.on_sync)();
        Ok(())
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        (self.on_rename)()?;
        craft_atomic::RealFs.rename(from, to)
    }

    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        match self.link {
            Some(error) => Err(error()),
            None => craft_atomic::RealFs.hard_link(from, to),
        }
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        craft_atomic::RealFs.remove(path)
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        craft_atomic::RealFs.sync_dir(dir)
    }

    fn set_permissions(&self, file: &std::fs::File, perms: std::fs::Permissions) -> io::Result<()> {
        craft_atomic::RealFs.set_permissions(file, perms)
    }

    #[cfg(unix)]
    fn set_group(&self, file: &std::fs::File, gid: u32) -> io::Result<()> {
        craft_atomic::RealFs.set_group(file, gid)
    }
}

#[test]
fn a_volume_without_hard_links_creates_nothing() {
    let dir = TempDir::new("no-links");
    let path = dir.0.join("rules.md");
    // 1 is `EPERM` on Unix and `ERROR_INVALID_FUNCTION` on Windows, which FAT volumes give.
    let errors: [&dyn Fn() -> io::Error; 2] = [&|| io::ErrorKind::Unsupported.into(), &|| io::Error::from_raw_os_error(1)];
    for link in errors {
        let err = RealFs::create_new_on(&Busy { link: Some(link), ..Busy::default() }, &path, b"ours\n").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Unsupported, "{err}");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0, "a file was left behind");
    }
}

#[test]
fn a_link_that_fails_for_another_reason_keeps_its_error() {
    let dir = TempDir::new("link-error");
    let path = dir.0.join("rules.md");
    let busy = Busy { link: Some(&|| io::ErrorKind::PermissionDenied.into()), ..Busy::default() };
    let err = RealFs::create_new_on(&busy, &path, b"ours\n").unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0, "a file was left behind");
}

const NO_WAIT: craft_atomic::RenameRetry = craft_atomic::RenameRetry { attempts: 1, first_delay_ms: 0 };

#[test]
fn an_edit_during_the_flush_or_between_renames_is_kept() {
    let dir = TempDir::new("late-edit");
    let path = dir.0.join("rules.md");
    let edit = || std::fs::write(&path, b"saved by editor\n").unwrap();
    let locked = || {
        edit();
        Err(io::ErrorKind::PermissionDenied.into())
    };
    for busy in [Busy { on_sync: &edit, ..Busy::default() }, Busy { on_rename: &locked, ..Busy::default() }] {
        std::fs::write(&path, b"one\n").unwrap();
        let outcome = RealFs::replace_on(&busy, NO_WAIT, &path, b"two\n", ContentHash::of(b"one\n")).unwrap();
        assert_eq!(outcome, Some(Found::Bytes(b"saved by editor\n".to_vec())));
        assert_eq!(std::fs::read(&path).unwrap(), b"saved by editor\n");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1, "a temporary file was left behind");
    }
}

/// The link names another file with the expected content by the time of the rename, and the file
/// it named before was edited.
#[cfg(unix)]
#[test]
fn a_link_that_moves_to_another_file_during_the_write_stops_it() {
    let dir = TempDir::new("moved-link");
    let (path, old, new) = (dir.0.join("rules.md"), dir.0.join("old.md"), dir.0.join("new.md"));
    std::fs::write(&old, b"one\n").unwrap();
    std::fs::write(&new, b"one\n").unwrap();
    std::os::unix::fs::symlink("old.md", &path).unwrap();
    let h = ContentHash::of(b"one\n");
    assert_eq!(RealFs::replace_on(&Busy::default(), NO_WAIT, &path, b"one\n", h).unwrap(), None);
    let repoint = || {
        std::fs::write(&old, b"edited\n").unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("new.md", &path).unwrap();
    };
    let busy = Busy { on_sync: &repoint, ..Busy::default() };
    assert_eq!(RealFs::replace_on(&busy, NO_WAIT, &path, b"two\n", h).unwrap(), Some(Found::Bytes(b"one\n".to_vec())));
    assert_eq!(std::fs::read(&old).unwrap(), b"edited\n");
    assert_eq!(std::fs::read(&new).unwrap(), b"one\n");
}

#[cfg(unix)]
#[test]
fn a_fifo_at_the_path_is_refused_without_waiting_for_a_writer() {
    let dir = TempDir::new("fifo");
    let path = dir.0.join("rules.md");
    assert!(std::process::Command::new("mkfifo").arg(&path).status().unwrap().success());
    let err = RealFs.read(&path, 10).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{err}");
    let err = write_checked(&RealFs, &path, Expect::Absent, b"ours\n").unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{err}");
    let err = RealFs.read(&dir.0, 10).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{err}");
}

#[test]
fn a_folder_at_the_path_is_refused_and_never_read_as_missing() {
    let dir = TempDir::new("folder");
    let folder = dir.0.join("rules.md");
    std::fs::create_dir(&folder).unwrap();
    let with_separator = PathBuf::from(format!("{}{}", folder.display(), std::path::MAIN_SEPARATOR));
    for path in [&folder, &with_separator] {
        let err = RealFs.read(path, 10).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{}: {err}", path.display());
        let err = write_checked(&RealFs, path, Expect::Absent, b"ours\n").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{}: {err}", path.display());
        let err = write_checked(&RealFs, path, Expect::Hash(ContentHash::of(b"ours\n")), b"two\n").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{}: {err}", path.display());
    }
    assert!(std::fs::metadata(&folder).unwrap().is_dir());
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1, "a file was left behind");
    assert_eq!(RealFs.read(&dir.0.join("missing.md"), 10).unwrap(), Found::Missing);
}

/// A symbolic link that names a missing file reads as missing, and a first write creates the file
/// it names and keeps the link.
#[cfg(unix)]
#[test]
fn a_link_to_a_missing_file_reads_as_missing_and_a_first_write_creates_its_target() {
    let dir = TempDir::new("dangling-link");
    let path = dir.0.join("rules.md");
    let target = dir.0.join("target.md");
    std::os::unix::fs::symlink("target.md", &path).unwrap();
    assert_eq!(RealFs.read(&path, 10).unwrap(), Found::Missing);
    let outcome = write_checked(&RealFs, &path, Expect::Absent, b"ours\n").unwrap();
    assert_eq!(outcome, WriteOutcome::Written(ContentHash::of(b"ours\n")));
    assert!(std::fs::symlink_metadata(&path).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read(&target).unwrap(), b"ours\n");
    assert_eq!(RealFs.read(&path, 10).unwrap(), Found::Bytes(b"ours\n".to_vec()));

    let in_missing_folder = dir.0.join("elsewhere.md");
    std::os::unix::fs::symlink("missing/target.md", &in_missing_folder).unwrap();
    assert_eq!(RealFs.read(&in_missing_folder, 10).unwrap(), Found::Missing);
    assert!(write_checked(&RealFs, &in_missing_folder, Expect::Absent, b"ours\n").is_err());
    assert!(!dir.0.join("missing").exists());
}

/// A link to a missing file is replaced by a file, repointed, removed or made to loop while the
/// first write is flushed. The write creates nothing at the file the link named before.
#[cfg(unix)]
#[test]
fn a_link_to_a_missing_file_that_changes_during_a_first_write_stops_it() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new("moved-dangling-link");
    let (path, old) = (dir.0.join("rules.md"), dir.0.join("old.md"));
    let replace = || std::fs::write(&path, b"edited\n").unwrap();
    let repoint = || symlink("new.md", &path).unwrap();
    let remove = || ();
    let make_loop = || symlink("rules.md", &path).unwrap();
    let cases: [(&str, &dyn Fn(), io::ErrorKind); 4] = [
        ("replaced", &replace, io::ErrorKind::AlreadyExists),
        ("repointed", &repoint, io::ErrorKind::AlreadyExists),
        ("removed", &remove, io::ErrorKind::AlreadyExists),
        ("loop", &make_loop, io::ErrorKind::InvalidInput),
    ];
    for (name, change, kind) in cases {
        let _ = std::fs::remove_file(&path);
        symlink("old.md", &path).unwrap();
        let on_sync = || {
            std::fs::remove_file(&path).unwrap();
            change();
        };
        let err = RealFs::create_new_on(&Busy { on_sync: &on_sync, ..Busy::default() }, &path, b"ours\n").expect_err(name);
        assert_eq!(err.kind(), kind, "{name}: {err}");
        assert!(!old.exists(), "{name}: a file was created where the link pointed before");
        let left = std::fs::read_dir(&dir.0).unwrap().filter(|e| e.as_ref().unwrap().path() != path).count();
        assert_eq!(left, 0, "{name}: a file was left behind");
        if name == "replaced" {
            assert_eq!(std::fs::read(&path).unwrap(), b"edited\n");
        }
    }
}

/// A folder that cannot be opened is still a folder, not an unreadable file.
#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_opened_is_refused_as_a_folder() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = TempDir::new("closed-folder");
    let folder = dir.0.join("rules.md");
    std::fs::create_dir(&folder).unwrap();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000)).unwrap();
    let result = RealFs.read(&folder, 10);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    let err = result.unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{err}");
}

/// Files under `/proc` report a size of 0 and hold more.
#[cfg(target_os = "linux")]
#[test]
fn a_file_holding_more_than_its_reported_size_is_read_only_to_the_limit() {
    let path = Path::new("/proc/self/status");
    assert_eq!(std::fs::metadata(path).unwrap().len(), 0);
    assert_eq!(RealFs.read(path, 10).unwrap(), Found::TooLarge(11));
}

#[test]
fn the_real_file_system_checks_again_just_before_it_replaces() {
    let dir = TempDir::new("replace-race");
    let path = dir.0.join("rules.md");
    std::fs::write(&path, b"one\n").unwrap();
    let h = ContentHash::of(b"one\n");
    let write = |path: &Path, bytes: &[u8]| std::fs::write(path, bytes).unwrap();
    let fs = EditAfterRead { inner: &RealFs, edit: RefCell::new(Some(b"saved by editor\n".to_vec())), write: &write };
    let outcome = write_checked(&fs, &path, Expect::Hash(h), b"two\n").unwrap();
    assert_eq!(outcome, WriteOutcome::Changed(Found::Bytes(b"saved by editor\n".to_vec())));
    assert_eq!(std::fs::read(&path).unwrap(), b"saved by editor\n");
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1, "a temporary file was left behind");
}
