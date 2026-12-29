//! Finding programs on `PATH`, with `PATHEXT` on Windows. Nothing is run.

use std::ffi::OsStr;
#[cfg(windows)]
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[cfg(windows)]
const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

/// The first match for `name` on the `PATH` of this process. See [`which_in`].
pub fn which(name: impl AsRef<OsStr>) -> Option<PathBuf> {
    let path = std::env::var_os("PATH");
    executable_paths(name.as_ref(), path.as_deref()).next()
}

/// The match for `name` in each folder of `path` (a `PATH`-style list), in their order, each path
/// once. A folder gives at most one match: on Windows, the first extension in `PATHEXT` order that
/// names a file, which is the one the system would start.
///
/// A `name` with more than one path component, or an absolute one, is not looked up: it is
/// returned when it names an executable file, relative to the current folder. An empty `name`
/// and empty entries of `path` match nothing. On Unix a match is a regular file this process may
/// execute (`access` with `X_OK`). On Windows a match is a file. A name ending in `.COM`, `.EXE`,
/// `.BAT`, `.CMD` or a configured `PATHEXT` suffix is looked up as written. Other names are tried
/// with each suffix in `PATHEXT` in turn, defaulting to those four suffixes when unset.
pub fn which_in(name: impl AsRef<OsStr>, path: Option<impl AsRef<OsStr>>) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for hit in executable_paths(name.as_ref(), path.as_ref().map(AsRef::as_ref)) {
        if !found.contains(&hit) {
            found.push(hit);
        }
    }
    found
}

fn executable_paths<'a>(name: &'a OsStr, path: Option<&'a OsStr>) -> impl Iterator<Item = PathBuf> + 'a {
    let name = Path::new(name);
    let explicit = name.is_absolute() || name.components().count() > 1;
    #[cfg(windows)]
    let choose = {
        let pathext = std::env::var_os("PATHEXT").unwrap_or_else(|| OsString::from(DEFAULT_PATHEXT));
        move |base, explicit| first_candidate(base, explicit, &pathext)
    };
    #[cfg(not(windows))]
    let choose = first_candidate;

    let direct = explicit.then(|| choose(name.to_path_buf(), true)).flatten();
    let search = path.filter(|_| !explicit && !name.as_os_str().is_empty());
    direct.into_iter().chain(
        search
            .into_iter()
            .flat_map(std::env::split_paths)
            .filter(|dir| !dir.as_os_str().is_empty())
            .filter_map(move |dir| choose(dir.join(name), false)),
    )
}

#[cfg(windows)]
fn first_candidate(base: PathBuf, explicit: bool, pathext: &OsStr) -> Option<PathBuf> {
    if explicit && base.extension().is_some() && is_executable(&base) {
        return Some(base);
    }
    let pathext = pathext.to_string_lossy();
    let exts = pathext.split(';').filter(|ext| !ext.is_empty());
    let has_ext = base.extension().and_then(OsStr::to_str).is_some_and(|ext| {
        exts.clone().chain(DEFAULT_PATHEXT.split(';')).any(|candidate| candidate.trim_start_matches('.').eq_ignore_ascii_case(ext))
    });
    if has_ext {
        return is_executable(&base).then_some(base);
    }
    exts.map(|ext| {
        let mut with: OsString = base.as_os_str().to_owned();
        with.push(ext);
        PathBuf::from(with)
    })
    .find(|candidate| is_executable(candidate))
}

#[cfg(not(windows))]
fn first_candidate(base: PathBuf, _explicit: bool) -> Option<PathBuf> {
    is_executable(&base).then_some(base)
}

/// A regular file that this process may execute, as `access(X_OK)` tells: the execute bit that
/// applies to this user, and not on a mount that forbids execution.
#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file()) && rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

#[cfg(all(test, windows))]
#[test]
fn a_named_executable_can_be_found_when_pathext_omits_exe() -> std::io::Result<()> {
    let executable = std::env::current_exe()?;
    assert_eq!(first_candidate(executable.clone(), false, OsStr::new(".CMD")), Some(executable));
    Ok(())
}
