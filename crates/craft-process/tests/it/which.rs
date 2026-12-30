//! Finding programs on a search path.

use std::io;
use std::path::{Path, PathBuf};

use craft_process::which_in;

/// Writes a file that the platform counts as a program, and returns the name to look it up by.
fn program(dir: &Path, stem: &str) -> io::Result<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(stem);
        std::fs::write(&path, "#!/bin/sh\n")?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(not(unix))]
    std::fs::write(dir.join(format!("{stem}.exe")), "")?;
    Ok(stem.to_owned())
}

#[test]
fn every_folder_with_the_program_is_listed_in_path_order() {
    let root = crate::scratch("which-order").unwrap();
    let (first, second, empty) = (root.join("first"), root.join("second"), root.join("empty"));
    for dir in [&first, &second, &empty] {
        std::fs::create_dir(dir).unwrap();
    }
    let name = program(&second, "tool").unwrap();
    program(&first, "tool").unwrap();
    let path = std::env::join_paths([&empty, &second, &first, &second]).unwrap();
    let found: Vec<PathBuf> = which_in(&name, Some(path));
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found[0].starts_with(&second) && found[1].starts_with(&first), "{found:?}");
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(windows)]
#[test]
fn windows_case_variants_keep_the_first_accessible_spelling() {
    let root = crate::scratch("which-case-windows").unwrap();
    let original = root.join("ProgramFolder");
    let variant = root.join("PROGRAMFOLDER");
    std::fs::create_dir(&original).unwrap();
    program(&original, "tool").unwrap();
    let path = std::env::join_paths([&variant, &original]).unwrap();
    let expected = if variant.is_dir() { &variant } else { &original }.join("tool.exe");
    assert_eq!(which_in("tool.exe", Some(path)), [expected]);
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(windows)]
#[test]
fn an_explicit_windows_path_can_name_a_file_with_an_unlisted_extension() {
    let dir = crate::scratch("which-explicit-windows").unwrap();
    let path = dir.join("tool.craft-explicit-fixture");
    std::fs::write(&path, "").unwrap();
    assert_eq!(which_in(&path, None::<&str>), [path]);
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn a_file_without_an_execute_bit_is_not_a_program() {
    use std::os::unix::fs::PermissionsExt;
    let dir = crate::scratch("which-plain").unwrap();
    let path = dir.join("notes");
    std::fs::write(&path, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(which_in("notes", Some(&dir)).is_empty());
    assert!(which_in(&path, None::<&str>).is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn a_file_only_its_group_may_execute_is_not_a_program_for_its_owner() {
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::getuid().is_root() {
        return; // Root may execute a file with any execute bit set.
    }
    let dir = crate::scratch("which-group").unwrap();
    let path = dir.join("tool");
    std::fs::write(&path, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o610)).unwrap();
    assert!(which_in("tool", Some(&dir)).is_empty());
    assert!(which_in(&path, None::<&str>).is_empty());
    let _ = std::fs::remove_dir_all(dir);
}
