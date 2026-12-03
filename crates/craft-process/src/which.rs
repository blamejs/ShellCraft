//! Finding programs on `PATH`, with `PATHEXT` on Windows. Nothing is run.

use std::ffi::OsStr;
#[cfg(windows)]
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The first match for `name` on the `PATH` of this process. See [`which_in`].
pub fn which(name: impl AsRef<OsStr>) -> Option<PathBuf> {
    which_in(name, std::env::var_os("PATH")).into_iter().next()
}

/// Every match for `name` in the folders of `path` (a `PATH`-style list), in their order, each
/// path once.
///
/// A `name` with more than one path component, or an absolute one, is not looked up: it is
/// returned when it names an executable file, relative to the current folder. An empty `name`
/// and empty entries of `path` match nothing. On Unix a match is a file with an execute bit set;
/// on Windows it is a file, and a `name` without one of the extensions in `PATHEXT` (by default
/// `.COM`, `.EXE`, `.BAT` and `.CMD`) is tried with each of them in turn.
pub fn which_in(name: impl AsRef<OsStr>, path: Option<impl AsRef<OsStr>>) -> Vec<PathBuf> {
    let name = Path::new(name.as_ref());
    let mut found = Vec::new();
    if name.as_os_str().is_empty() {
        return found;
    }
    if name.is_absolute() || name.components().count() > 1 {
        found.extend(candidates(name).into_iter().find(|c| is_executable(c)));
        return found;
    }
    let Some(path) = path else { return found };
    for dir in std::env::split_paths(path.as_ref()) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        if let Some(hit) = candidates(&dir.join(name)).into_iter().find(|c| is_executable(c))
            && !found.contains(&hit)
        {
            found.push(hit);
        }
    }
    found
}

#[cfg(windows)]
fn candidates(base: &Path) -> Vec<PathBuf> {
    let pathext = std::env::var_os("PATHEXT").unwrap_or_else(|| OsString::from(".COM;.EXE;.BAT;.CMD"));
    let exts: Vec<String> = pathext.to_string_lossy().split(';').filter(|e| !e.is_empty()).map(str::to_owned).collect();
    let has_ext = base.extension().and_then(OsStr::to_str).is_some_and(|e| exts.iter().any(|x| x.trim_start_matches('.').eq_ignore_ascii_case(e)));
    if has_ext {
        return vec![base.to_path_buf()];
    }
    exts.iter()
        .map(|ext| {
            let mut with: OsString = base.as_os_str().to_owned();
            with.push(ext);
            PathBuf::from(with)
        })
        .collect()
}

#[cfg(not(windows))]
fn candidates(base: &Path) -> Vec<PathBuf> {
    vec![base.to_path_buf()]
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}
