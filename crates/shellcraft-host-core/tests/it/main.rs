#![cfg(unix)]

use std::io::ErrorKind;
use std::path::Path;

use shellcraft_host_core::InProcessSession;
use shellcraft_proto::session::{ScreenSize, SessionId};

#[test]
fn empty_screen_is_rejected_before_launching_the_helper() -> Result<(), Box<dyn std::error::Error>> {
    let id = "40fd6499-7058-4776-99fe-bc11ec342166".parse::<SessionId>()?;
    let size = ScreenSize { columns: 0, rows: 24 };
    let result = InProcessSession::login_shell(id, size, 100, None, Path::new("/does-not-exist/pty-helper"));
    assert_eq!(result.err().map(|error| error.kind()), Some(ErrorKind::InvalidInput));
    Ok(())
}
