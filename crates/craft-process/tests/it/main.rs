//! Integration tests of `craft-process`: real programs, run through the public API.

mod read;
mod run;
mod which;

use std::path::PathBuf;

/// A new, empty folder for one test, under the system's temporary folder.
pub fn scratch(test: &str) -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("craft-process-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}
