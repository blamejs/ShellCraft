//! Bounded reads of regular files.

use craft_process::{ReadError, read_capped};

#[test]
fn a_file_is_read_up_to_its_limit_and_refused_past_it() {
    let dir = crate::scratch("read-limit").unwrap();
    let path = dir.join("data");
    std::fs::write(&path, b"0123456789").unwrap();
    assert_eq!(read_capped(&path, 10).unwrap(), b"0123456789");
    assert!(matches!(read_capped(&path, 9), Err(ReadError::TooLarge { .. })));
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(target_os = "linux")]
#[test]
fn a_file_that_reports_no_size_is_still_held_to_its_limit() {
    let path = std::path::Path::new("/proc/self/status");
    assert_eq!(std::fs::metadata(path).unwrap().len(), 0);
    assert!(read_capped(path, 1 << 20).unwrap().starts_with(b"Name:"));
    assert!(matches!(read_capped(path, 16), Err(ReadError::TooLarge { limit: 16 })));
}

#[test]
fn a_folder_is_not_read() {
    let dir = crate::scratch("read-folder").unwrap();
    assert!(matches!(read_capped(&dir, u64::MAX), Err(ReadError::NotRegular)));
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn a_fifo_is_refused_without_waiting_for_a_writer() {
    let dir = crate::scratch("read-fifo").unwrap();
    let fifo = dir.join("fifo");
    assert!(craft_process::Command::new("mkfifo").arg(&fifo).run().unwrap().success());
    assert!(matches!(read_capped(&fifo, 1024), Err(ReadError::NotRegular)));
    let _ = std::fs::remove_dir_all(dir);
}
