#![no_main]

use craft_chat::{CallError, Response, WireFormat as _};
use craft_chat_openai::OpenAiWire;
use craft_chat_openai::refusal::MAX_MESSAGE;
use libfuzzer_sys::fuzz_target;

// Any status, header values and body classify and read without failing, and a kept message is
// short and holds no key. The first two bytes pick the status; the rest is split at the first
// zero byte into the header values and the body, which leaves the zero byte out. Without a zero
// byte the body is empty.
fuzz_target!(|data: &[u8]| {
    let Some((&[high, low], rest)) = data.split_first_chunk::<2>() else { return };
    let status = 100 + u16::from_be_bytes([high, low]) % 500;
    let (values, body) = rest.split_at(rest.iter().position(|&b| b == 0).unwrap_or(rest.len()));
    let body = body.get(1..).unwrap_or_default();
    let values = String::from_utf8_lossy(values);
    let mut values = values.split('\n');
    let mut next = || values.next().unwrap_or_default().to_owned();
    let headers = vec![
        ("retry-after".to_owned(), next()),
        ("date".to_owned(), next()),
        ("x-ratelimit-limit-tokens".to_owned(), next()),
        ("x-ratelimit-remaining-tokens".to_owned(), next()),
        ("x-ratelimit-reset-tokens".to_owned(), next()),
    ];
    let response = Response { status, headers: &headers, body };
    let wire = OpenAiWire::new("fuzz");
    if let CallError::Invalid { message, .. } = wire.classify(&response) {
        // `sk-` at the start of a word part, as a key would start.
        let key = message
            .match_indices("sk-")
            .any(|(at, _)| !message.get(..at).and_then(|before| before.chars().next_back()).is_some_and(char::is_alphanumeric));
        assert!(message.chars().count() <= MAX_MESSAGE && !key);
    }
    let _ = wire.readings(&response);
});
