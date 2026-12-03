//! Refused calls become the errors the accounts layer acts on, and rate-limit headers become
//! readings.

use std::time::Duration;

use craft_chat::{CallError, Fault, LimitKind, ReadingSource, Refill, Reported, Response, ServerTime, WireFormat as _};
use craft_chat_anthropic::refusal::{BRIEF_LIMIT, MAX_MESSAGE, NO_RETRY_AFTER};

use crate::support::{self, FILE_GONE, INVALID, OVERLOADED, RATE_LIMIT, SPEND_CAP};

fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect()
}

fn classify(status: u16, pairs: &[(&str, &str)], body: &str) -> CallError {
    let headers = headers(pairs);
    support::wire().classify(&Response { status, headers: &headers, body: body.as_bytes() })
}

fn limit(error: CallError) -> craft_chat::Limit {
    match error {
        CallError::Limited(limit) => limit,
        other => panic!("not a limit: {other:?}"),
    }
}

const NOW: ServerTime = ServerTime::from_unix_millis(1_800_000_000_000);

#[test]
fn a_short_retry_after_is_a_brief_limit() {
    let seconds = BRIEF_LIMIT.as_secs().to_string();
    let limit = limit(classify(429, &[("retry-after", &seconds)], RATE_LIMIT));
    assert_eq!(limit.kind(), LimitKind::Brief);
    assert_eq!(limit.retry_after(), Some(BRIEF_LIMIT));
}

#[test]
fn a_long_retry_after_is_a_lasting_limit_on_the_account() {
    let seconds = (BRIEF_LIMIT.as_secs() + 1).to_string();
    let limit = limit(classify(429, &[("retry-after", &seconds)], RATE_LIMIT));
    assert_eq!(limit.kind(), LimitKind::Lasting);
    assert!(limit.meters().is_empty(), "a limit names a meter the headers do not name");
    assert!(limit.ends_at(NOW) > NOW.checked_add(BRIEF_LIMIT));
}

#[test]
fn a_limit_without_retry_after_lasts_and_is_tried_again_later() {
    for body in [RATE_LIMIT, SPEND_CAP, "not json"] {
        let limit = limit(classify(429, &[], body));
        assert_eq!(limit.kind(), LimitKind::Lasting, "{body}");
        assert_eq!(limit.ends_at(NOW), NOW.checked_add(NO_RETRY_AFTER), "the account is never tried again: {body}");
    }
}

#[test]
fn the_spend_cap_is_lasting_even_with_a_short_retry_after() {
    assert_eq!(limit(classify(429, &[("retry-after", "5")], SPEND_CAP)).kind(), LimitKind::Lasting);
}

#[test]
fn a_rejected_credential_is_unauthorized() {
    assert_eq!(classify(401, &[], r#"{"type":"error","error":{"type":"authentication_error","message":"bad"}}"#), CallError::Unauthorized);
}

#[test]
fn provider_failures_are_retried_unless_the_provider_says_not_to() {
    assert_eq!(classify(529, &[], OVERLOADED), CallError::Transport(Fault::Provider));
    assert_eq!(classify(500, &[("x-should-retry", "true")], "{}"), CallError::Transport(Fault::Provider));
    assert!(matches!(classify(500, &[("x-should-retry", "False")], "{}"), CallError::Invalid { status: Some(500), .. }));
}

#[test]
fn a_missing_file_names_its_id() {
    assert_eq!(classify(404, &[], FILE_GONE), CallError::FileGone { file: "file_fixtureGone-01".into() });
    let other = r#"{"type":"error","error":{"type":"not_found_error","message":"No such model"}}"#;
    assert!(matches!(classify(404, &[], other), CallError::Invalid { status: Some(404), .. }));
}

#[test]
fn an_invalid_request_keeps_the_provider_message_without_secrets() {
    let CallError::Invalid { status, message } = classify(400, &[], INVALID) else { panic!("not invalid") };
    assert_eq!(status, Some(400));
    assert!(message.contains("invalid_request_error") && message.contains("max_tokens: must be a whole number"), "{message}");

    let secret = r#"{"error":{"type":"invalid_request_error","message":"key \"sk-ant-api03-abc\" and\u0007 bell\nline"}}"#;
    let CallError::Invalid { message, .. } = classify(400, &[], secret) else { panic!("not invalid") };
    assert!(!message.contains("sk-ant-") && !message.contains("abc"), "a key survives: {message}");
    assert!(!message.chars().any(char::is_control), "a control character survives: {message:?}");

    let long = format!(r#"{{"error":{{"type":"invalid_request_error","message":"{}"}}}}"#, "\u{e9}".repeat(MAX_MESSAGE * 2));
    let CallError::Invalid { message, .. } = classify(400, &[], &long) else { panic!("not invalid") };
    assert!(message.chars().count() <= MAX_MESSAGE, "the message is not cut");
}

const DATE: &str = "Wed, 02 Dec 2026 10:00:00 GMT";

fn rate_headers() -> Vec<(String, String)> {
    let mut pairs = vec![("date".to_owned(), DATE.to_owned())];
    for (meter, limit, remaining, reset) in [
        ("requests", "50", "49", "2026-12-02T10:00:01Z"),
        ("tokens", "90000", "80000", "2026-12-02T10:00:07Z"),
        ("input-tokens", "60000", "59000", "2026-12-02T10:00:02.500Z"),
        ("output-tokens", "30000", "21000", "2026-12-02T02:00:30-08:00"),
    ] {
        pairs.push((format!("anthropic-ratelimit-{meter}-limit"), limit.to_owned()));
        pairs.push((format!("anthropic-ratelimit-{meter}-remaining"), remaining.to_owned()));
        pairs.push((format!("anthropic-ratelimit-{meter}-reset"), reset.to_owned()));
    }
    pairs
}

#[test]
fn rate_limit_headers_become_bucket_readings_taken_at_the_response_date() {
    let headers = rate_headers();
    let readings = support::wire().readings(&Response { status: 200, headers: &headers, body: &[] });
    let names: Vec<&str> = readings.iter().map(|r| r.meter().as_str()).collect();
    assert_eq!(names, ["requests", "tokens", "input-tokens", "output-tokens"]);
    let date = ServerTime::from_unix_millis(1_796_205_600_000);
    for reading in &readings {
        assert_eq!(reading.read_at(), date);
        assert_eq!(reading.source(), ReadingSource::CallResponse);
        assert!(matches!(reading.reported(), Reported::Remaining { remaining, limit } if remaining < limit));
    }
    let full_in: Vec<Option<Duration>> = readings
        .iter()
        .map(|r| match r.refill() {
            Refill::Continuous { full_in } => full_in,
            other => panic!("not a bucket: {other:?}"),
        })
        .collect();
    assert_eq!(
        full_in,
        [Some(Duration::from_secs(1)), Some(Duration::from_secs(7)), Some(Duration::from_millis(2500)), Some(Duration::from_secs(30))]
    );
    let refused = support::wire().readings(&Response { status: 429, headers: &headers, body: &[] });
    assert!(refused.iter().all(|r| r.source() == ReadingSource::LimitError));
}

#[test]
fn a_response_without_a_date_yields_no_readings() {
    let headers: Vec<_> = rate_headers().into_iter().filter(|(n, _)| n != "date").collect();
    assert!(support::wire().readings(&Response { status: 200, headers: &headers, body: &[] }).is_empty());
}

#[test]
fn a_header_that_cannot_be_read_leaves_its_meter_out() {
    let mut headers = rate_headers();
    for (name, value) in &mut headers {
        match name.as_str() {
            "anthropic-ratelimit-requests-limit" => *value = "0".into(),
            "anthropic-ratelimit-tokens-remaining" => *value = "-3".into(),
            "anthropic-ratelimit-input-tokens-reset" => *value = "soon".into(),
            _ => {}
        }
    }
    let readings = support::wire().readings(&Response { status: 200, headers: &headers, body: &[] });
    let names: Vec<&str> = readings.iter().map(|r| r.meter().as_str()).collect();
    assert_eq!(names, ["input-tokens", "output-tokens"]);
    assert_eq!(readings[0].refill(), Refill::Continuous { full_in: None }, "an unreadable reset gives a refill time");
}

#[test]
fn a_reset_before_the_date_counts_as_full_now() {
    let mut headers = rate_headers();
    for (name, value) in &mut headers {
        if name == "anthropic-ratelimit-requests-reset" {
            *value = "2026-12-02T09:59:00Z".into();
        }
    }
    let readings = support::wire().readings(&Response { status: 200, headers: &headers, body: &[] });
    assert_eq!(readings[0].refill(), Refill::Continuous { full_in: Some(Duration::ZERO) });
}
