//! Damaged stored readings fail cleanly, and any reading that is accepted keeps its rules.
//! Damaged HTTP dates fail cleanly. Damaged event streams decode the same however their bytes are
//! split.

use craft_chat::time::MAX_HTTP_DATE;
use craft_chat::{Reading, Refill, ResetBasis, ServerTime, SseDecoder, SseError, SseEvent};
use craft_testkit::hostile::{HammerConfig, hammer};

const SEEDS: [&str; 3] = [
    r#"{"meter":"seven_day","reported":{"used_percent":37.4},"left":6260,"refill":{"shape":"fixed","resets_at":1767225600000,"basis":"announced"},"status":"warning","read_at":1767200000000,"source":"usage_feed"}"#,
    r#"{"meter":"requests","reported":{"remaining":{"remaining":17,"limit":50}},"refill":{"shape":"bucket","full_in_ms":40000},"read_at":-1,"source":"call_response"}"#,
    r#"{"meter":"five_hour","reported":{"used_percent":100},"refill":{"shape":"fixed","basis":"unknown"},"read_at":0,"source":"limit_error"}"#,
];

fn check(data: &[u8]) {
    let Ok(reading) = serde_json::from_slice::<Reading>(data) else { return };
    assert_eq!(Some(reading.left()), reading.reported().left(), "what is left does not follow the reported value");
    if let Refill::Reset { at, basis } = reading.refill() {
        assert_eq!(at.is_none(), basis == ResetBasis::Unknown, "a reset time and its basis disagree");
    }
    if let Some(until) = reading.spent_until() {
        assert!(reading.left().is_empty() && until > reading.read_at());
    }
    let again = serde_json::to_vec(&reading).unwrap();
    assert_eq!(serde_json::from_slice::<Reading>(&again).unwrap(), reading, "a reading does not read back the same");
}

#[test]
fn damaged_stored_readings_fail_cleanly() {
    for (i, seed) in SEEDS.iter().enumerate() {
        assert!(serde_json::from_str::<Reading>(seed).is_ok(), "seed {i} does not read");
        hammer(&HammerConfig::new(&format!("craft-chat reading seed {i}"), 4_000), seed.as_bytes(), check);
    }
}

const DATE_SEEDS: [&str; 3] = ["Wed, 02 Dec 2026 10:00:00 GMT(UTC) (a (b\\) c))", "Wednesday, 02-Dec-26 10:00:00 GMT", "Wed Dec  2 10:00:00 2026"];

/// A date that is accepted reads the same with a comment after it.
fn check_date(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    let Some(at) = ServerTime::from_http_date(&text) else { return };
    let commented = format!("{}(x)", text.trim_ascii());
    if commented.len() <= MAX_HTTP_DATE {
        assert_eq!(ServerTime::from_http_date(&commented), Some(at), "a comment changes the date {text:?}");
    }
}

#[test]
fn damaged_http_dates_fail_cleanly() {
    for (i, seed) in DATE_SEEDS.iter().enumerate() {
        assert!(ServerTime::from_http_date(seed).is_some(), "seed {i} does not read");
        hammer(&HammerConfig::new(&format!("craft-chat http date seed {i}"), 4_000), seed.as_bytes(), check_date);
    }
}

const SSE_LIMIT: usize = 256;

const SSE_SEEDS: [&str; 3] = [
    "event: text\r\ndata: Hel\r\n\r\nevent: text\ndata: lo\n\n: ping\n\nevent: stop\rdata: end_turn\r\r",
    "\u{feff}data: {\"type\":\"delta\",\"text\":\"caf\u{e9}\"}\ndata\ndata:  two\nid: 4\nretry: 10\n\n",
    "event: usage\ndata: 12 3\n\nevent: opaque\ndata: c2lnbmF0dXJl\n\nevent: stop\ndata: tool_use\n\n",
];

/// The events of `data` fed `size` bytes at a time, and the error that ended them, if any.
fn decode_in(data: &[u8], size: usize) -> (Vec<SseEvent>, Option<SseError>) {
    let mut decoder = SseDecoder::new(SSE_LIMIT);
    let mut out = Vec::new();
    for chunk in data.chunks(size) {
        if let Err(error) = decoder.feed(chunk, &mut out) {
            return (out, Some(error));
        }
    }
    decoder.finish();
    (out, None)
}

fn check_sse(data: &[u8]) {
    let whole = decode_in(data, data.len().max(1));
    for size in [1, 3, 7] {
        assert_eq!(decode_in(data, size), whole, "the events change when the bytes arrive {size} at a time");
    }
    assert!(whole.0.iter().all(|e| e.data.len() <= SSE_LIMIT && e.event.len() <= SSE_LIMIT), "an event is over the limit");
}

#[test]
fn damaged_event_streams_decode_the_same_however_they_are_split() {
    for (i, seed) in SSE_SEEDS.iter().enumerate() {
        let (events, error) = decode_in(seed.as_bytes(), seed.len());
        assert_eq!((events.len(), error), ([3, 1, 3][i], None), "seed {i} does not decode");
        hammer(&HammerConfig::new(&format!("craft-chat sse seed {i}"), 4_000), seed.as_bytes(), check_sse);
    }
}

#[test]
fn events_before_an_oversized_one_are_kept_however_the_bytes_are_split() {
    let stream = format!("data: kept\n\ndata: {}\n\n", "x".repeat(SSE_LIMIT));
    let (events, error) = decode_in(stream.as_bytes(), stream.len());
    assert_eq!(events, [SseEvent { event: String::new(), data: "kept".into() }]);
    assert_eq!(error, Some(SseError::TooLarge));
    check_sse(stream.as_bytes());
}
