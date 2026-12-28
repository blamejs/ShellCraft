use std::ffi::OsStr;
use std::path::PathBuf;

use craft_pty::{FALLBACK_SHELL, Pty, shell_from};

#[test]
fn shell_from_takes_an_absolute_executable_and_falls_back_otherwise() {
    assert_eq!(shell_from(Some(OsStr::new(FALLBACK_SHELL))), PathBuf::from(FALLBACK_SHELL));
    assert_eq!(shell_from(None), PathBuf::from(FALLBACK_SHELL));
    assert_eq!(shell_from(Some(OsStr::new("sh"))), PathBuf::from(FALLBACK_SHELL));
    assert_eq!(shell_from(Some(OsStr::new(""))), PathBuf::from(FALLBACK_SHELL));
    assert_eq!(shell_from(Some(OsStr::new("/no/such/shell"))), PathBuf::from(FALLBACK_SHELL));
    // A folder is not a shell.
    assert_eq!(shell_from(Some(OsStr::new("/"))), PathBuf::from(FALLBACK_SHELL));
}

#[test]
fn adopt_refuses_a_descriptor_that_is_not_a_pty_master() {
    let (read, _write) = rustix::pipe::pipe().unwrap();
    let err = Pty::adopt(read).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
}
