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
/// An absolute path or a name with several path components bypasses `PATH`. A relative path is
/// checked from the current folder. An empty `name` and empty entries of `path` match nothing.
/// On Unix a match is a regular file this process may execute (`access` with `X_OK`).
///
/// On Windows a match is a file. When searching `PATH`, a name ending in `.COM`, `.EXE`, `.BAT`
/// or `.CMD` is checked as written before trying suffixes. Names already ending in another
/// configured suffix are tried as written. Explicit filesystem paths also allow a literal file
/// with an unlisted suffix. Suffix lookup uses the order in `PATHEXT`, defaulting to those four
/// suffixes when unset. Case variants of the same file retain the first PATH spelling.
pub fn which_in(name: impl AsRef<OsStr>, path: Option<impl AsRef<OsStr>>) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for hit in executable_paths(name.as_ref(), path.as_ref().map(AsRef::as_ref)) {
        if found.contains(&hit) {
            continue;
        }
        #[cfg(windows)]
        if found.iter().any(|previous| same_windows_case_variant(previous, &hit)) {
            continue;
        }
        found.push(hit);
    }
    found
}

#[cfg(windows)]
fn same_windows_case_variant(first: &Path, second: &Path) -> bool {
    let first_text = first.to_string_lossy();
    let second_text = second.to_string_lossy();
    let matching_case = first_text.eq_ignore_ascii_case(&second_text)
        || (!first_text.is_ascii() || !second_text.is_ascii()) && first_text.to_lowercase() == second_text.to_lowercase();
    if !matching_case {
        return false;
    }
    // Case-sensitive Windows directories can hold distinct files with case-variant names.
    matches!((first.canonicalize(), second.canonicalize()), (Ok(first), Ok(second)) if first == second)
}

fn executable_paths<'a>(name: &'a OsStr, path: Option<&'a OsStr>) -> impl Iterator<Item = PathBuf> + 'a {
    let name = Path::new(name);
    let explicit = name.is_absolute() || name.components().count() > 1;
    #[cfg(windows)]
    let mut choose = {
        let pathext = std::env::var_os("PATHEXT").unwrap_or_else(|| OsString::from(DEFAULT_PATHEXT));
        let mut candidate = OsString::new();
        move |base, explicit| first_candidate(base, explicit, &pathext, &mut candidate)
    };
    #[cfg(not(windows))]
    let choose = first_candidate;

    let direct = explicit.then(|| choose(name.to_path_buf(), true)).flatten();
    let on_path = path
        .filter(|_| !explicit && !name.as_os_str().is_empty())
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| !dir.as_os_str().is_empty())
        .filter_map(move |mut dir| {
            dir.push(name);
            choose(dir, false)
        });
    direct.into_iter().chain(on_path)
}

#[cfg(windows)]
fn first_candidate(base: PathBuf, explicit: bool, pathext: &OsStr, candidate: &mut OsString) -> Option<PathBuf> {
    if explicit && base.extension().is_some() && is_executable(&base) {
        return Some(base);
    }
    let pathext = pathext.to_string_lossy();
    let exts = pathext.split(';').filter(|ext| !ext.is_empty());
    let extension = base.extension().and_then(OsStr::to_str);
    let conventional =
        extension.is_some_and(|ext| DEFAULT_PATHEXT.split(';').any(|candidate| candidate.trim_start_matches('.').eq_ignore_ascii_case(ext)));
    if conventional && !explicit {
        if is_executable(&base) {
            return Some(base);
        }
    } else if extension.is_some_and(|ext| exts.clone().any(|candidate| candidate.trim_start_matches('.').eq_ignore_ascii_case(ext))) {
        return is_executable(&base).then_some(base);
    }
    for ext in exts {
        candidate.clear();
        candidate.reserve(base.as_os_str().len() + ext.len());
        candidate.push(&base);
        candidate.push(ext);
        if is_executable(Path::new(candidate.as_os_str())) {
            return Some(std::mem::take(candidate).into());
        }
    }
    None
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
    assert_eq!(first_candidate(executable.clone(), false, OsStr::new(".CMD"), &mut OsString::new()), Some(executable));
    Ok(())
}

#[cfg(all(test, windows))]
#[test]
fn a_named_windows_executable_uses_suffix_order_after_a_literal_miss() -> std::io::Result<()> {
    let name = format!("craft-process-lookup-{}.exe", std::process::id());
    let base = std::env::current_exe()?.with_file_name(name);
    let fallback = base.with_extension("exe.CMD");
    std::fs::OpenOptions::new().write(true).create_new(true).open(&fallback)?;
    let mut candidate = OsString::new();
    let narrowed = first_candidate(base.clone(), false, OsStr::new(".CMD"), &mut candidate);
    let standard = first_candidate(base.clone(), false, OsStr::new(".EXE;.CMD"), &mut candidate);
    let direct = first_candidate(base.clone(), true, OsStr::new(".EXE;.CMD"), &mut candidate);
    std::fs::OpenOptions::new().write(true).create_new(true).open(&base)?;
    let literal = first_candidate(base.clone(), false, OsStr::new(".EXE;.CMD"), &mut candidate);
    std::fs::remove_file(&base)?;
    std::fs::remove_file(&fallback)?;
    assert_eq!(narrowed, Some(fallback.clone()));
    assert_eq!(standard, Some(fallback));
    assert_eq!(direct, None);
    assert_eq!(literal, Some(base));
    Ok(())
}
