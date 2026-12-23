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

fn error_body(kind: &str, message: &str) -> String {
    serde_json::json!({"type": "error", "error": {"type": kind, "message": message}}).to_string()
}

#[test]
fn a_file_id_is_a_whole_word_and_not_a_parameter_name() {
    for message in ["Unknown file_id for this workspace", "profile_main not found", "file_ids: at most 10", "afile_A1 is gone"] {
        let error = classify(404, &[], &error_body("not_found_error", message));
        assert!(matches!(error, CallError::Invalid { status: Some(404), .. }), "{message}: {error:?}");
    }
    for (message, file) in [
        ("File not found: file_011CNha8iCJcU1wXNR6q4V8w", "file_011CNha8iCJcU1wXNR6q4V8w"),
        ("file_id `file_9x` has expired", "file_9x"),
        ("'file_Abc' does not exist", "file_Abc"),
        ("file_A1 is gone", "file_A1"),
    ] {
        assert_eq!(classify(404, &[], &error_body("not_found_error", message)), CallError::FileGone { file: file.into() }, "{message}");
    }
}

#[test]
fn a_refused_request_that_says_its_file_is_missing_is_a_missing_file() {
    for message in ["The file file_7Q has expired", "File file_7Q Not Found", "file_7Q does not exist", "file_7Q was deleted"] {
        let body = error_body("invalid_request_error", message);
        for status in [400, 403, 410] {
            assert_eq!(classify(status, &[], &body), CallError::FileGone { file: "file_7Q".into() }, "{status} {message}");
        }
    }
    let damaged = error_body("invalid_request_error", "The file file_7Q is not a valid PDF");
    assert!(matches!(classify(400, &[], &damaged), CallError::Invalid { status: Some(400), .. }), "a damaged file is resent");
}

#[test]
fn a_spend_limit_the_user_set_is_a_lasting_limit() {
    for message in [
        "You have reached your specified API usage limits. You will regain access on 2027-01-01 at 00:00 UTC.",
        "You have reached your specified workspace API usage limits. You will regain access on 2027-01-01 at 00:00 UTC.",
    ] {
        let spend = limit(classify(400, &[], &error_body("invalid_request_error", message)));
        assert_eq!(spend.kind(), LimitKind::Lasting, "{message}");
        assert_eq!(spend.ends_at(NOW), NOW.checked_add(NO_RETRY_AFTER), "{message}");
    }
    let other = error_body("invalid_request_error", "You have reached the end of the context");
    assert!(matches!(classify(400, &[], &other), CallError::Invalid { status: Some(400), .. }));
    let other_type = error_body("permission_error", "You have reached your specified API usage limits.");
    assert!(matches!(classify(400, &[], &other_type), CallError::Invalid { status: Some(400), .. }));
}

#[test]
fn a_contract_spend_limit_is_lasting_even_with_a_short_retry_after() {
    let body = r#"{"type":"error","error":{"type":"rate_limit_error","message":"limit","details":{"error_code":"contract_spend_limit_reached"}}}"#;
    assert_eq!(limit(classify(429, &[("retry-after", "5")], body)).kind(), LimitKind::Lasting);
}

#[test]
fn a_fractional_retry_after_is_kept() {
    let brief = limit(classify(429, &[("retry-after", "1.5")], RATE_LIMIT));
    assert_eq!((brief.kind(), brief.retry_after()), (LimitKind::Brief, Some(Duration::from_millis(1500))));
    for value in ["-1", "soon", "NaN", "1e400"] {
        let unread = limit(classify(429, &[("retry-after", value)], RATE_LIMIT));
        assert_eq!(unread.ends_at(NOW), NOW.checked_add(NO_RETRY_AFTER), "{value}");
    }
}

#[test]
fn timeouts_and_conflicts_are_retried_and_the_retry_header_is_followed() {
    for status in [408, 409] {
        assert_eq!(classify(status, &[], "{}"), CallError::Transport(Fault::Provider), "{status}");
        assert!(matches!(classify(status, &[("x-should-retry", "false")], "{}"), CallError::Invalid { .. }), "{status}");
    }
    assert_eq!(classify(400, &[("x-should-retry", " TRUE ")], INVALID), CallError::Transport(Fault::Provider));
    assert!(matches!(classify(400, &[("x-should-retry", "maybe")], INVALID), CallError::Invalid { status: Some(400), .. }));
}

#[test]
fn the_retry_header_does_not_hide_a_rejected_credential_a_limit_or_a_missing_file() {
    for value in ["true", "false"] {
        let header = ("x-should-retry", value);
        assert_eq!(classify(401, &[header], "{}"), CallError::Unauthorized, "{value}");
        assert_eq!(limit(classify(429, &[header, ("retry-after", "5")], RATE_LIMIT)).kind(), LimitKind::Brief, "{value}");
        assert_eq!(limit(classify(429, &[header], SPEND_CAP)).kind(), LimitKind::Lasting, "{value}");
        assert!(matches!(classify(404, &[header], FILE_GONE), CallError::FileGone { .. }), "{value}");
    }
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

/// The readings of [`rate_headers`] with the header `name` set to `value`.
fn readings_with(name: &str, value: &str) -> Vec<craft_chat::Reading> {
    let headers: Vec<_> = rate_headers().into_iter().map(|(n, v)| if n == name { (n, value.to_owned()) } else { (n, v) }).collect();
    support::wire().readings(&Response { status: 200, headers: &headers, body: &[] })
}

#[test]
fn a_date_header_is_read_in_each_http_and_mail_form_and_a_malformed_one_gives_no_readings() {
    let date = ServerTime::from_unix_millis(1_796_205_600_000);
    for same in [
        "Wed, 02 Dec 2026 10:00:00 +0000",
        "Wed, 02 Dec 2026 05:00:00 -0500",
        "Wed, 02 Dec 2026 09:30:00 -0030",
        "Thu, 03 Dec 2026 09:59:00 +2359",
        "Tue, 01 Dec 2026 10:01:00 -2359",
        "Wed, 02 Dec 2026 05:00:00 EST",
        "Wed, 02 Dec 2026 02:00:00 pst",
        "Wed, 02 Dec 2026 10:00:00 Z",
        "Wed, 02 Dec 2026 10:00:00 A",
        "Wed, 02 Dec 2026 10:00:00 GMT (comment)",
        "Wed, 02 Dec 2026 10:00:00 GMT(UTC) (comment)",
        "Wednesday, 02-Dec-26 10:00:00 GMT",
        "Wed Dec  2 10:00:00 2026",
        "02 Dec 2026 10:00:00 UT",
        "Wed, 2 Dec 2026 10:00:00 GMT",
        "  Wed, 02 Dec 2026 10:00:00 GMT  ",
    ] {
        let readings = readings_with("date", same);
        assert_eq!(readings.len(), 4, "{same:?}");
        assert!(readings.iter().all(|r| r.read_at() == date), "{same:?}");
    }
    for bad in [
        "",
        "yesterday",
        "Wed, 02 Dec 2026 10:00:00",
        "Thu, 02 Dec 2026 10:00:00 GMT",
        "Wed, 31 Feb 2026 10:00:00 GMT",
        "Wed, 02 Dec 2026 24:00:00 GMT",
        "Wed, 02 Dec 2026 10:00:00 -2400",
        "Wed, 02 Dec 2026 10:00:00 +2400",
        "Wed, 02 Dec 2026 10:00:00 +2559",
        "Wed, 02 Dec 2026 10:00:00 +9900",
        "Wed, 02 Dec 99999 10:00:00 GMT",
        "Wed, 02 Dec 2026 10:00:00 GMT and more",
        "Wed, 02 Dec 2026 10:00:00 CEST",
        "Wed, 02 Dec 2026 10: 00:00 CEST",
        "Wed, 02 Dec 2026 10:00:00 CEST (comment)",
        "Wed, 02 Dec 2026 10:00:00 UTC",
        "Wed, 02 Dec 2026 10:00:00 abcde",
        "Wed, 02 Dec 2026 10:00:00 J",
        "Wed, 02 D\u{e9}c 2026 10:00:00 GMT",
        "Wed,\u{0} 02 Dec 2026 10:00:00 GMT",
        "2026-12-02T10:00:00Z",
    ] {
        assert!(readings_with("date", bad).is_empty(), "{bad:?}");
    }
}

#[test]
fn a_reset_is_read_in_each_rfc_3339_form_and_a_malformed_one_gives_no_refill_time() {
    let reset = "anthropic-ratelimit-requests-reset";
    let full_in = |value: &str| match readings_with(reset, value)[0].refill() {
        Refill::Continuous { full_in } => full_in,
        other => panic!("not a bucket: {other:?}"),
    };
    for (value, wait) in [
        ("2026-12-02t10:00:01z", Duration::from_secs(1)),
        ("2026-12-02 10:00:01Z", Duration::from_secs(1)),
        ("2026-12-02T15:30:01+05:30", Duration::from_secs(1)),
        ("2026-12-02T09:30:01-00:30", Duration::from_secs(1)),
        ("2026-12-02T10:00:01.250999999Z", Duration::from_millis(1250)),
        ("2026-12-02T10:00:01.250000000000000000001Z", Duration::from_millis(1250)),
        ("2026-12-02T10:00:01.2509999999999-00:00", Duration::from_millis(1250)),
        ("2026-12-02T10:00:00.0009Z", Duration::ZERO),
    ] {
        assert_eq!(full_in(value), Some(wait), "{value:?}");
    }
    for bad in [
        "",
        "soon",
        "2026-12-02T10:00:01",
        "2026-13-02T10:00:01Z",
        "2026-02-30T10:00:01Z",
        "2026-12-02T10:01Z",
        "2026-12-02T10Z",
        "20261202T100001Z",
        "2026-12-2T10:00:01Z",
        "2026-12-02T10:00:01+24:00",
        "2026-12-02T10:00:01+05:60",
        "2026-12-02T10:00:01+0530",
        "2026-12-02T10:00:01+05",
        "2026-12-02T10:00:01Z[UTC]",
        "2026-12-02T10:00:01,5Z",
        "2026-12-02T10:00:01.Z",
        "2026-12-02T10:00:01Z and more",
        "2026-12-02X10:00:01Z",
        "2026-12-02\u{e9}10:00:01Z",
        "Wed, 02 Dec 2026 10:00:01 GMT",
    ] {
        assert_eq!(full_in(bad), None, "{bad:?}");
    }
}
