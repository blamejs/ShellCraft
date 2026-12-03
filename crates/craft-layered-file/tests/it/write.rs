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

    fn replace(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        *self.writes.borrow_mut() += 1;
        self.files.borrow_mut().insert(path.into(), bytes.to_vec());
        Ok(())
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
