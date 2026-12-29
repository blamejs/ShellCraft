#![no_main]

use craft_chat::Response;
use craft_chat_anthropic::AnthropicWire;
use craft_chat_anthropic::files;
use libfuzzer_sys::fuzz_target;

// Any reply to an upload or a delete reads without failing, and a read file id is not empty,
// holds no control character, and can be deleted. The first byte picks the status.
fuzz_target!(|data: &[u8]| {
    let Some((&pick, body)) = data.split_first() else { return };
    let status = if pick % 2 == 0 { 200 } else { 400 + u16::from(pick % 100) };
    let response = Response { status, headers: &[], body };
    if let Ok(uploaded) = files::uploaded(&response) {
        assert!(!uploaded.id.is_empty() && !uploaded.id.chars().any(char::is_control));
        assert!(AnthropicWire::new("fuzz").delete_file(&uploaded.id).is_ok());
    }
    let _ = files::deleted(&response, "file_fuzz1");
});
