//! Refused calls and rate-limit readings against the error and rate-limit pages.

use std::time::Duration;

use craft_chat::{CallError, Fault, Limit, LimitKind, ReadingSource, Refill, Reported, Response, ServerTime, WireFormat as _};
use craft_chat_openai::refusal::{BRIEF_WITHOUT_RETRY_AFTER, MAX_MESSAGE, NO_RETRY_AFTER};

use crate::support::{self, ADMISSION, FILE_GONE, OVERLOADED, RATE_LIMIT, SPEND_LIMIT, UNSUPPORTED, USAGE_LIMIT};

fn classify(status: u16, headers: &[(&str, &str)], body: &str) -> CallError {
    let headers: Vec<(String, String)> = headers.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect();
    support::wire().classify(&Response { status, headers: &headers, body: body.as_bytes() })
}

fn limit(error: CallError) -> Limit {
    match error {
        CallError::Limited(limit) => limit,
        other => panic!("not a limit: {other:?}"),
    }
}

fn summary(limit: &Limit) -> (LimitKind, Option<Duration>) {
    (limit.kind(), limit.retry_after())
}

#[test]
fn a_rejected_token_is_unauthorized() {
    assert_eq!(classify(401, &[], ADMISSION), CallError::Unauthorized);
    assert_eq!(classify(401, &[], ""), CallError::Unauthorized);
}

#[test]
fn a_slow_down_waits_its_retry_after_or_a_short_backoff() {
    assert_eq!(summary(&limit(classify(429, &[("retry-after", "20")], RATE_LIMIT))), (LimitKind::Brief, Some(Duration::from_secs(20))));
    assert_eq!(summary(&limit(classify(429, &[("Retry-After", "1.5")], RATE_LIMIT))), (LimitKind::Brief, Some(Duration::from_millis(1500))));
    assert_eq!(summary(&limit(classify(429, &[], RATE_LIMIT))), (LimitKind::Brief, Some(BRIEF_WITHOUT_RETRY_AFTER)));
}

#[test]
fn a_retry_after_date_is_measured_from_the_response_date() {
    let date = ("date", "Wed, 02 Dec 2026 10:00:00 GMT");
    let at = |when: &str| summary(&limit(classify(429, &[date, ("retry-after", when)], RATE_LIMIT)));
    assert_eq!(at("Wed, 02 Dec 2026 10:00:30 GMT"), (LimitKind::Brief, Some(Duration::from_secs(30))));
    assert_eq!(at("Wed, 02 Dec 2026 10:05:00 GMT"), (LimitKind::Lasting, Some(Duration::from_secs(300))));
    assert_eq!(at("Wed, 02 Dec 2026 09:59:00 GMT"), (LimitKind::Brief, Some(Duration::ZERO)));
    let undated = classify(429, &[("retry-after", "Wed, 02 Dec 2026 10:00:30 GMT")], RATE_LIMIT);
    assert_eq!(summary(&limit(undated)), (LimitKind::Brief, Some(BRIEF_WITHOUT_RETRY_AFTER)), "a date with nothing to measure it from");
}

#[test]
fn a_retry_after_date_is_read_in_each_http_and_mail_form_and_a_malformed_one_is_no_hint() {
    let wait = |date: &str, when: &str| summary(&limit(classify(429, &[("date", date), ("retry-after", when)], RATE_LIMIT)));
    let date = "Wed, 02 Dec 2026 10:00:00 GMT";
    for (date, when) in [
        (date, "Wed, 02 Dec 2026 10:00:30 +0000"),
        (date, "Wed, 02 Dec 2026 05:00:30 -0500"),
        (date, "Wed, 02 Dec 2026 05:00:30 EST"),
        (date, "02 Dec 2026 10:00:30 UT"),
        (date, "Wed, 2 Dec 2026 10:00:30 GMT"),
        (date, "Wed, 02 Dec 2026 09:30:30 -0030"),
        (date, "Thu, 03 Dec 2026 09:59:30 +2359"),
        (date, "Tue, 01 Dec 2026 10:01:30 -2359"),
        (date, "Wed, 02 Dec 2026 02:00:30 pst"),
        (date, "Wed, 02 Dec 2026 10:00:30 Z"),
        (date, "Wed, 02 Dec 2026 10:00:30 A"),
        (date, "Wed, 02 Dec 2026 10:00:30 GMT (comment)"),
        (date, "Wed, 02 Dec 2026 10:00:30 GMT(UTC) (comment)"),
        (date, "Wednesday, 02-Dec-26 10:00:30 GMT"),
        ("Wed Dec  2 10:00:00 2026", "Wed Dec  2 10:00:30 2026"),
        ("Wed, 02 Dec 2026 09:30:00 -0030", "Wed, 02 Dec 2026 10:00:30 GMT"),
        ("Wed, 02 Dec 2026 11:00:00 +0100", "Wed, 02 Dec 2026 10:00:30 GMT"),
    ] {
        assert_eq!(wait(date, when), (LimitKind::Brief, Some(Duration::from_secs(30))), "{date:?} {when:?}");
    }
    for bad in [
        "",
        "soon",
        "Wed, 02 Dec 2026 10:00:30",
        "Thu, 02 Dec 2026 10:00:30 GMT",
        "Wed, 31 Feb 2026 10:00:30 GMT",
        "Wed, 02 Dec 2026 24:00:30 GMT",
        "Wed, 02 Dec 2026 10:00:30 -2400",
        "Wed, 02 Dec 2026 10:00:30 +2400",
        "Wed, 02 Dec 2026 10:00:30 +2559",
        "Wed, 02 Dec 2026 10:00:30 +9900",
        "Wed, 02 Dec 99999 10:00:30 GMT",
        "Wed, 02 Dec 2026 10:00:30 GMT and more",
        "Wed, 02 Dec 2026 10:00:30 CEST",
        "Wed, 02 Dec 2026 10: 00:30 CEST",
        "Wed, 02 Dec 2026 10:00:30 CEST (comment)",
        "Wed, 02 Dec 2026 10:00:30 UTC",
        "Wed, 02 Dec 2026 10:00:30 abcde",
        "Wed, 02 Dec 2026 10:00:30 J",
        "Wed, 02 D\u{e9}c 2026 10:00:30 GMT",
        "2026-12-02T10:00:30Z",
    ] {
        assert_eq!(wait(date, bad), (LimitKind::Brief, Some(BRIEF_WITHOUT_RETRY_AFTER)), "retry-after {bad:?}");
        assert_eq!(wait(bad, "Wed, 02 Dec 2026 10:00:30 GMT"), (LimitKind::Brief, Some(BRIEF_WITHOUT_RETRY_AFTER)), "date {bad:?}");
    }
}

#[test]
fn a_field_of_an_unexpected_type_leaves_the_others() {
    let body = r#"{"error":{"type":"invalid_request_error","code":400,"message":"bad value","param":["x"]}}"#;
    assert_eq!(classify(400, &[], body), CallError::Invalid { status: Some(400), message: "invalid_request_error: bad value".into() });
    let body = r#"{"error":"not an object","detail":"Direct routing is not enabled."}"#;
    assert_eq!(classify(403, &[], body), CallError::Invalid { status: Some(403), message: "detail: Direct routing is not enabled.".into() });
}

#[test]
fn a_long_retry_after_is_a_lasting_limit() {
    assert_eq!(summary(&limit(classify(429, &[("retry-after", "61")], RATE_LIMIT))), (LimitKind::Lasting, Some(Duration::from_secs(61))));
    assert_eq!(summary(&limit(classify(429, &[("retry-after", "60")], RATE_LIMIT))).0, LimitKind::Brief);
}

#[test]
fn quota_usage_and_spend_limits_are_lasting_whatever_the_retry_after() {
    for body in [
        USAGE_LIMIT,
        SPEND_LIMIT,
        r#"{"error":{"type":"insufficient_quota","code":null,"message":"m"}}"#,
        r#"{"error":{"type":"invalid_request_error","code":"billing_hard_limit_reached","message":"m"}}"#,
        r#"{"error":{"type":"insufficient_quota","code":429,"message":"m"}}"#,
    ] {
        for headers in [&[][..], &[("retry-after", "5")], &[("retry-after", "3600")]] {
            let limit = limit(classify(429, headers, body));
            assert_eq!(limit.kind(), LimitKind::Lasting, "{body} {headers:?}");
            assert!(limit.retry_after() >= Some(NO_RETRY_AFTER), "a quota refusal is retried early: {body} {headers:?}");
        }
    }
}

#[test]
fn a_429_with_no_sign_that_it_is_brief_is_lasting() {
    for body in ["", "{}", r#"{"detail":"busy"}"#] {
        assert_eq!(summary(&limit(classify(429, &[], body))), (LimitKind::Lasting, Some(NO_RETRY_AFTER)), "{body}");
    }
    for bad in ["-1", "soon", "NaN", "inf"] {
        assert_eq!(summary(&limit(classify(429, &[("retry-after", bad)], ""))).1, Some(NO_RETRY_AFTER), "{bad}");
    }
}

#[test]
fn server_errors_are_provider_faults_and_other_refusals_are_invalid() {
    assert_eq!(classify(503, &[("retry-after", "5")], OVERLOADED), CallError::Transport(Fault::Provider));
    assert_eq!(classify(500, &[], ""), CallError::Transport(Fault::Provider));
    assert_eq!(classify(503, &[], ADMISSION), CallError::Transport(Fault::Provider));
    let CallError::Invalid { status, message } = classify(403, &[], ADMISSION) else { panic!("not invalid") };
    assert_eq!((status, message.as_str()), (Some(403), "detail: Direct routing is not enabled for this account."));
    let CallError::Invalid { message, .. } = classify(400, &[], UNSUPPORTED) else { panic!("not invalid") };
    assert!(message.starts_with("subscription_sharing_unsupported_capability: ") && message.contains("temperature"), "{message}");
}

#[test]
fn a_refusal_that_names_a_missing_file_is_a_missing_file() {
    assert_eq!(classify(404, &[], FILE_GONE), CallError::FileGone { file: "file-Fixture7Q2".into() });
    let message = |text: &str| format!(r#"{{"error":{{"type":"invalid_request_error","message":"{text}"}}}}"#);
    assert_eq!(classify(400, &[], &message("file-9x has expired")), CallError::FileGone { file: "file-9x".into() });
    for (status, text) in
        [(400, "file-9x is damaged"), (404, "the file-id parameter is unknown"), (404, "profile-9 not found"), (404, "no file named here")]
    {
        assert!(matches!(classify(status, &[], &message(text)), CallError::Invalid { .. }), "{status} {text}");
    }
}

#[test]
fn a_kept_message_holds_no_key_or_token_and_is_cut() {
    let body = |text: &str| format!(r#"{{"error":{{"type":"invalid_request_error","message":"{text}"}}}}"#);
    let CallError::Invalid { message, .. } = classify(400, &[], &body("bad key 'sk-proj-abc123' and token eyJhbGciOi.x.y for task-1\\u0007")) else {
        panic!("not invalid")
    };
    assert!(!message.contains("sk-proj") && !message.contains("eyJ") && message.contains("key [removed] and"), "{message}");
    assert!(message.contains("task-1") && !message.chars().any(char::is_control), "{message}");
    let CallError::Invalid { message, .. } = classify(400, &[], &body(&"é".repeat(5000))) else { panic!("not invalid") };
    assert_eq!(message.chars().count(), MAX_MESSAGE);
}

fn headers(extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut all = vec![("date".to_owned(), "Wed, 02 Dec 2026 10:00:00 GMT".to_owned())];
    all.extend(extra.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())));
    all
}

#[test]
fn rate_limit_headers_become_bucket_readings_at_the_response_date() {
    let headers = headers(&[
        ("x-ratelimit-limit-requests", "60"),
        ("x-ratelimit-remaining-requests", "59"),
        ("x-ratelimit-reset-requests", "1s"),
        ("x-ratelimit-limit-tokens", "150000"),
        ("x-ratelimit-remaining-tokens", "149984"),
        ("x-ratelimit-reset-tokens", "6m0s"),
        ("x-ratelimit-limit-project-tokens", "60000"),
        ("x-ratelimit-remaining-project-tokens", "0"),
        ("x-ratelimit-reset-project-tokens", "1.5s20ms"),
    ]);
    let readings = support::wire().readings(&Response { status: 200, headers: &headers, body: b"" });
    let found: Vec<(&str, Reported, Refill)> = readings.iter().map(|r| (r.meter().as_str(), r.reported(), r.refill())).collect();
    let full = |ms| Refill::Continuous { full_in: Some(Duration::from_millis(ms)) };
    assert_eq!(
        found,
        [
            ("requests", Reported::Remaining { remaining: 59, limit: 60 }, full(1000)),
            ("tokens", Reported::Remaining { remaining: 149_984, limit: 150_000 }, full(360_000)),
            ("project-tokens", Reported::Remaining { remaining: 0, limit: 60_000 }, full(1520)),
        ]
    );
    assert!(readings.iter().all(|r| r.read_at() == ServerTime::from_unix_millis(1_796_205_600_000)));
    assert!(readings.iter().all(|r| r.source() == ReadingSource::CallResponse));
    assert!(readings[2].left().is_empty());
    let refused = support::wire().readings(&Response { status: 429, headers: &headers, body: b"" });
    assert_eq!(refused.len(), 3);
    assert!(refused.iter().all(|r| r.source() == ReadingSource::LimitError), "a refusal's readings come from a limit error");
}

#[test]
fn readings_need_a_date_and_readable_values() {
    let no_date = vec![("x-ratelimit-limit-requests".to_owned(), "60".to_owned()), ("x-ratelimit-remaining-requests".to_owned(), "59".to_owned())];
    assert!(support::wire().readings(&Response { status: 200, headers: &no_date, body: b"" }).is_empty());
    let headers = headers(&[
        ("x-ratelimit-limit-requests", "0"),
        ("x-ratelimit-remaining-requests", "0"),
        ("x-ratelimit-limit-tokens", "100"),
        ("x-ratelimit-remaining-tokens", "-1"),
        ("x-ratelimit-limit-project-tokens", "100"),
        ("x-ratelimit-remaining-project-tokens", "50"),
        ("x-ratelimit-reset-project-tokens", "6 minutes"),
    ]);
    let readings = support::wire().readings(&Response { status: 429, headers: &headers, body: b"" });
    assert_eq!(readings.len(), 1, "{readings:?}");
    assert_eq!(readings[0].meter().as_str(), "project-tokens");
    assert_eq!(readings[0].refill(), Refill::Continuous { full_in: None }, "an unreadable reset gives a time");
}
