#![no_main]

use std::process::Command;

use libfuzzer_sys::fuzz_target;

#[path = "../../src/launch_settings.rs"]
mod settings;

fuzz_target!(|data: &[u8]| {
    let mut command = Command::new("terminal-program");
    let _ = settings::apply_environment(&mut command, data);
});
