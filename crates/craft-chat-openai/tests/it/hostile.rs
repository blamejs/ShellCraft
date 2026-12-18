//! Damaged streams decode the same however their bytes are split and never yield events that
//! break the decoder's rules. Damaged refusals classify without failing.

use craft_chat::{CallError, Event, Message, Part, Response, Role, WireFormat as _};
use craft_chat_openai::refusal::MAX_MESSAGE;
use craft_testkit::hostile::{HammerConfig, hammer};

use crate::support::{
    self, ADMISSION, ERROR, FAILED, FILE_GONE, INCOMPLETE, OVERLOADED, RATE_LIMIT, REFUSAL, SPEND_LIMIT, TEXT, TOOLS, UNKNOWN, UNSUPPORTED,
    USAGE_LIMIT,
};

fn check_stream(data: &[u8]) {
    let whole = support::decode_in(data, data.len());
    for size in [1, 3, 7] {
        assert_eq!(support::decode_in(data, size), whole, "the events change when the bytes arrive {size} at a time");
    }
    let (events, _) = whole;
    let mut started = Vec::new();
    for (i, event) in events.iter().enumerate() {
        match event {
            Event::ToolCallStart { index, .. } => started.push(*index),
            Event::ToolArguments { index, .. } | Event::ToolCallEnd { index } => {
                assert!(started.contains(index), "a tool call event for a call that never started");
            }
            Event::Stop(_) => assert_eq!(i + 1, events.len(), "an event follows the stop"),
            Event::Opaque(opaque) => {
                let request =
                    support::request(vec![Message { role: Role::Assistant, parts: vec![Part::Opaque(opaque.clone())], cache: Default::default() }]);
                assert!(support::wire().encode(&request, &mut Vec::new()).is_ok(), "a decoded kept item cannot be sent back");
            }
            _ => {}
        }
    }
}

#[test]
fn damaged_streams_decode_the_same_however_they_are_split() {
    for (i, seed) in [TEXT, TOOLS, REFUSAL, INCOMPLETE, FAILED, ERROR, UNKNOWN].iter().enumerate() {
        hammer(&HammerConfig::new(&format!("craft-chat-openai stream seed {i}"), 2_000), seed.as_bytes(), check_stream);
    }
}

/// Whether `message` holds `sk-` at the start of a word part, as a key would start.
fn holds_key(message: &str) -> bool {
    message.match_indices("sk-").any(|(at, _)| !message.get(..at).and_then(|before| before.chars().next_back()).is_some_and(char::is_alphanumeric))
}

fn check_refusal(data: &[u8]) {
    let headers = vec![("retry-after".to_owned(), "30".to_owned())];
    for status in [400, 403, 404, 429, 500, 503] {
        let error = support::wire().classify(&Response { status, headers: &headers, body: data });
        if let CallError::Invalid { message, .. } = &error {
            assert!(message.chars().count() <= MAX_MESSAGE && !holds_key(message), "the message is too long or holds a key");
        }
        if let CallError::FileGone { file } = &error {
            assert!(file.starts_with("file-") && file.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
        }
    }
}

#[test]
fn damaged_refusals_classify_cleanly() {
    for (i, seed) in [RATE_LIMIT, USAGE_LIMIT, SPEND_LIMIT, UNSUPPORTED, ADMISSION, FILE_GONE, OVERLOADED].iter().enumerate() {
        hammer(&HammerConfig::new(&format!("craft-chat-openai refusal seed {i}"), 2_000), seed.as_bytes(), check_refusal);
    }
}

/// The rate-limit refusal for the given `date` and `retry-after` headers.
fn rate_limit(date: &str, retry_after: &str) -> CallError {
    let headers = vec![("date".to_owned(), date.to_owned()), ("retry-after".to_owned(), retry_after.to_owned())];
    support::wire().classify(&Response { status: 429, headers: &headers, body: RATE_LIMIT.as_bytes() })
}

fn check_date(data: &[u8]) {
    assert!(matches!(rate_limit(&String::from_utf8_lossy(data), "Wed, 02 Dec 2026 10:00:30 GMT"), CallError::Limited(_)));
}

fn check_retry_after(data: &[u8]) {
    assert!(matches!(rate_limit("Wed, 02 Dec 2026 10:00:00 GMT", &String::from_utf8_lossy(data)), CallError::Limited(_)));
}

#[test]
fn damaged_retry_dates_read_cleanly() {
    hammer(&HammerConfig::new("craft-chat-openai date header", 2_000), b"Wed, 02 Dec 2026 09:30:00 -0030", check_date);
    hammer(&HammerConfig::new("craft-chat-openai retry-after header", 2_000), b"Wed, 02 Dec 2026 10:00:30 GMT", check_retry_after);
}
