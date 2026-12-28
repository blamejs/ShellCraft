use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::process::Command;

use craft_testkit::hostile::{HammerConfig, hammer};

#[path = "../../src/launch_settings.rs"]
mod settings;

#[test]
fn settings_require_completion_and_apply_the_expected_overrides() {
    let mut command = Command::new("terminal-program");
    let mut message = Vec::new();
    message.extend_from_slice(&3u32.to_ne_bytes());
    message.extend_from_slice(b"OLD");
    message.extend_from_slice(&u32::MAX.to_ne_bytes());
    message.extend_from_slice(&3u32.to_ne_bytes());
    message.extend_from_slice(b"NEW");
    message.extend_from_slice(&1u32.to_ne_bytes());
    message.push(b'v');
    assert_eq!(settings::apply_environment(&mut command, message.as_slice()).unwrap_err().kind(), ErrorKind::UnexpectedEof);
    message.extend_from_slice(&u32::MAX.to_ne_bytes());
    settings::apply_environment(&mut command, message.as_slice()).unwrap();
    assert_eq!(
        command.get_envs().collect::<BTreeMap<_, _>>(),
        BTreeMap::from([(OsStr::new("NEW"), Some(OsStr::new("v"))), (OsStr::new("OLD"), None)])
    );
}

#[test]
fn damaged_settings_stay_within_the_decoder_contract() {
    let mut message = Vec::new();
    message.extend_from_slice(&1u32.to_ne_bytes());
    message.push(b'k');
    message.extend_from_slice(&0u32.to_ne_bytes());
    message.extend_from_slice(&u32::MAX.to_ne_bytes());
    hammer(&HammerConfig::new("PTY launch settings", 4_000), &message, |data| {
        let mut command = Command::new("terminal-program");
        let mut bytes = data;
        match settings::apply_environment(&mut command, &mut bytes) {
            Ok(()) => assert!(data[..data.len() - bytes.len()].ends_with(&u32::MAX.to_ne_bytes())),
            Err(error) => assert!(matches!(error.kind(), ErrorKind::UnexpectedEof | ErrorKind::InvalidData)),
        }
    });
}
