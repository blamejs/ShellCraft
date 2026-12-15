#![no_main]

use craft_chat::{CallError, Response, WireFormat as _};
use craft_chat_anthropic::AnthropicWire;
use craft_chat_anthropic::refusal::MAX_MESSAGE;
use libfuzzer_sys::fuzz_target;

// Any status, header values and body classify and read without failing, and a kept message is
// short and holds no key. The first two bytes pick the status; the rest is split at the first
// zero byte, which belongs to neither part, into the header values and the body. Without a zero
// byte the rest is all header values and the body is empty.
fuzz_target!(|data: &[u8]| {
    let Some((&[high, low], rest)) = data.split_first_chunk::<2>() else { return };
    let status = 100 + u16::from_be_bytes([high, low]) % 500;
    let mut parts = rest.splitn(2, |&b| b == 0);
    let values = parts.next().unwrap_or_default();
    let body = parts.next().unwrap_or_default();
    let values = String::from_utf8_lossy(values);
    let mut values = values.split('\n');
    let mut next = || values.next().unwrap_or_default().to_owned();
    let headers = vec![
        ("retry-after".to_owned(), next()),
        ("x-should-retry".to_owned(), next()),
        ("date".to_owned(), next()),
        ("anthropic-ratelimit-requests-limit".to_owned(), next()),
        ("anthropic-ratelimit-requests-remaining".to_owned(), next()),
        ("anthropic-ratelimit-requests-reset".to_owned(), next()),
    ];
    let response = Response { status, headers: &headers, body };
    let wire = AnthropicWire::new("fuzz");
    if let CallError::Invalid { message, .. } = wire.classify(&response) {
        assert!(message.chars().count() <= MAX_MESSAGE && !message.contains("sk-ant-"));
    }
    let _ = wire.readings(&response);
});
