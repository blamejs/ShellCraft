//! Damaged streams decode the same however their bytes are split and never yield events that
//! break the decoder's rules. Damaged refusals classify, and damaged file replies read, without
//! failing.
//! Inline documents with damaged media types either encode as JSON or return an invalid request error.

use craft_chat::{CallError, Event, FileKind, FileRef, FileSource, Message, Part, Response, Role, WireFormat as _};
use craft_chat_anthropic::files;
use craft_chat_anthropic::refusal::MAX_MESSAGE;
use craft_testkit::hostile::{HammerConfig, hammer};

use crate::support::{self, DELETED, ERROR, FILE_GONE, INVALID, OVERLOADED, RATE_LIMIT, REDACTED, SPEND_CAP, TEXT, TOOLS, UNKNOWN, UPLOADED};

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
                assert!(support::wire().encode(&request, &mut Vec::new()).is_ok(), "a decoded reasoning block cannot be sent back");
            }
            _ => {}
        }
    }
}

#[test]
fn damaged_streams_decode_the_same_however_they_are_split() {
    for (i, seed) in [TEXT, TOOLS, REDACTED, ERROR, UNKNOWN].iter().enumerate() {
        hammer(&HammerConfig::new(&format!("craft-chat-anthropic stream seed {i}"), 2_000), seed.as_bytes(), check_stream);
    }
}

fn check_refusal(data: &[u8]) {
    let headers = vec![("retry-after".to_owned(), "30".to_owned())];
    for status in [400, 404, 429, 500, 529] {
        let error = support::wire().classify(&Response { status, headers: &headers, body: data });
        if let CallError::Invalid { message, .. } = &error {
            assert!(message.chars().count() <= MAX_MESSAGE && !message.contains("sk-ant-"), "the message is too long or holds a key");
        }
        if let CallError::FileGone { file } = &error {
            assert!(file.starts_with("file_") && file.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
        }
    }
}

fn check_file_reply(data: &[u8]) {
    let response = Response { status: 200, headers: &[], body: data };
    if let Ok(uploaded) = files::uploaded(&response) {
        assert!(!uploaded.id.is_empty() && !uploaded.id.chars().any(char::is_control), "a read id is empty or holds a control character");
        assert!(support::wire().delete_file(&uploaded.id).is_ok(), "a read id cannot be deleted");
    }
    let _ = files::deleted(&response, "file_fixtureUpload-02");
}

#[test]
fn damaged_file_replies_read_cleanly() {
    for (i, seed) in [UPLOADED, DELETED].iter().enumerate() {
        hammer(&HammerConfig::new(&format!("craft-chat-anthropic file reply seed {i}"), 2_000), seed.as_bytes(), check_file_reply);
    }
}

#[test]
fn damaged_refusals_classify_cleanly() {
    for (i, seed) in [RATE_LIMIT, SPEND_CAP, FILE_GONE, INVALID, OVERLOADED].iter().enumerate() {
        hammer(&HammerConfig::new(&format!("craft-chat-anthropic refusal seed {i}"), 2_000), seed.as_bytes(), check_refusal);
    }
}

fn check_media_type(data: &[u8]) {
    let document = Part::File(FileRef {
        kind: FileKind::Document,
        media_type: String::from_utf8_lossy(data).into_owned(),
        source: FileSource::Inline(b"notes".to_vec()),
    });
    let request = support::request(vec![support::user(vec![document])]);
    let mut body = Vec::new();
    match support::wire().encode(&request, &mut body) {
        Ok(_) => {
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let source = &json["messages"][0]["content"][0]["source"];
            assert!(matches!(source["type"].as_str(), Some("text" | "base64")), "{source}");
        }
        Err(error) => assert!(matches!(error, CallError::Invalid { status: None, .. }), "{error:?}"),
    }
}

#[test]
fn damaged_media_types_encode_cleanly_or_are_rejected() {
    let seeds = [r#"text/plain; note="draft; charset=latin1"; charset="ut\f-8""#, "text/plain; charset=us-ascii", "application/pdf"];
    for (i, seed) in seeds.iter().enumerate() {
        hammer(&HammerConfig::new(&format!("craft-chat-anthropic media type seed {i}"), 2_000), seed.as_bytes(), check_media_type);
    }
}

/// The requests meter's readings with the given `date` and `-reset` headers.
fn requests_readings(date: &str, reset: &str) -> Vec<craft_chat::Reading> {
    let headers: Vec<(String, String)> = [
        ("date", date),
        ("anthropic-ratelimit-requests-limit", "50"),
        ("anthropic-ratelimit-requests-remaining", "49"),
        ("anthropic-ratelimit-requests-reset", reset),
    ]
    .iter()
    .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
    .collect();
    support::wire().readings(&Response { status: 200, headers: &headers, body: &[] })
}

fn check_date(data: &[u8]) {
    assert!(requests_readings(&String::from_utf8_lossy(data), "2026-12-02T10:00:01Z").len() <= 1);
}

fn check_reset(data: &[u8]) {
    assert_eq!(requests_readings("Wed, 02 Dec 2026 10:00:00 GMT", &String::from_utf8_lossy(data)).len(), 1, "a damaged reset drops the reading");
}

#[test]
fn damaged_rate_limit_dates_read_cleanly() {
    hammer(&HammerConfig::new("craft-chat-anthropic date header", 2_000), b"Wed, 02 Dec 2026 10:00:00 -0030", check_date);
    hammer(&HammerConfig::new("craft-chat-anthropic reset header", 2_000), b"2026-12-02T09:30:01.250999999999-00:30", check_reset);
}
