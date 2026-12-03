//! Refused calls and rate-limit readings.
//!
//! # Refused calls
//!
//! A refused call carries a status and a JSON body `{"type": "error", "error": {"type": ...,
//! "message": ..., "details": {"error_code": ...}}}`
//! (https://platform.claude.com/docs/en/api/errors). [`classify`] reads them as follows:
//!
//! | Response | Error |
//! |----------|-------|
//! | 401 | [`CallError::Unauthorized`] |
//! | 429 with a `retry-after` of 60 seconds or less, unless its `error_code` is the spend cap's `enforced_spend_limit_reached` | a brief [`Limit`] that ends after `retry-after` |
//! | Any other 429 with a `retry-after` | a lasting [`Limit`] on the whole account that ends after `retry-after` |
//! | 429 without `retry-after` | a lasting [`Limit`] on the whole account that ends after [`NO_RETRY_AFTER`] |
//! | 404 whose message names a file id (`file_...`) | [`CallError::FileGone`] |
//! | 5xx, 529 included, unless `x-should-retry: false` | [`CallError::Transport`] with [`Fault::Provider`] |
//! | anything else | [`CallError::Invalid`] with the status and the provider's message |
//!
//! The rate-limits page (https://platform.claude.com/docs/en/api/rate-limits) says to wait the
//! `retry-after` seconds, that a spend-cap 429 has no `retry-after` and keeps failing until access
//! resumes, and that a ramp-up 429 (`ramp_limit_exceeded`) carries a `retry-after`. The 60-second
//! line between a brief and a lasting limit and the 10 minutes of [`NO_RETRY_AFTER`] are this
//! crate's own values. No 429 names a meter, since the documented headers name none.
//!
//! The provider's message is kept for [`CallError::Invalid`], after its error type, once control
//! characters are turned into spaces, any word that holds `sk-ant-` (the prefix of the provider's keys) is
//! replaced with `[removed]`, and it is cut to [`MAX_MESSAGE`] characters.
//!
//! # Readings
//!
//! [`readings`] reads the documented `anthropic-ratelimit-{requests,tokens,input-tokens,
//! output-tokens}-{limit,remaining,reset}` headers of any response. Each family with a limit above
//! 0 and a remaining count becomes a [`Reading`] of the meter `requests`, `tokens`,
//! `input-tokens` or `output-tokens`. The page describes a token bucket that refills
//! continuously, so each meter is a bucket; its `-reset` time, in RFC 3339, gives how long until
//! it is full, measured from the response's `date` header. The reading is taken at that `date`,
//! so a response without a valid `date` header yields no readings. Headers that are missing or
//! cannot be read leave their meter out.

use std::borrow::Cow;
use std::time::Duration;

use chrono::DateTime;
use craft_chat::{CallError, Fault, Limit, MeterId, Reading, ReadingSource, Refill, Reported, Response, ServerTime};
use serde::Deserialize;

/// How long an account is left alone after a 429 that gives no `retry-after`.
pub const NO_RETRY_AFTER: Duration = Duration::from_secs(10 * 60);

/// The longest `retry-after` of a brief limit.
pub const BRIEF_LIMIT: Duration = Duration::from_secs(60);

/// The most characters kept of the provider's message.
pub const MAX_MESSAGE: usize = 1024;

/// The meters read from the `anthropic-ratelimit-<name>-*` headers.
pub const METERS: [&str; 4] = ["requests", "tokens", "input-tokens", "output-tokens"];

/// The error for a response whose status is not a success.
pub fn classify(response: &Response<'_>) -> CallError {
    let body: Option<Body<'_>> = serde_json::from_slice(response.body).ok();
    let error = body.as_ref().and_then(|b| b.error.as_ref());
    let code = error.and_then(|e| e.details.as_ref()).and_then(|d| d.error_code.as_deref());
    match response.status {
        401 => CallError::Unauthorized,
        429 => {
            let retry_after = response.header("retry-after").and_then(|v| v.trim().parse::<u64>().ok()).map(Duration::from_secs);
            let spend_cap = code == Some("enforced_spend_limit_reached");
            CallError::Limited(match retry_after {
                Some(wait) if wait <= BRIEF_LIMIT && !spend_cap => Limit::brief(wait),
                Some(wait) => Limit::lasting(Vec::new(), None, Some(wait)),
                None => Limit::lasting(Vec::new(), None, Some(NO_RETRY_AFTER)),
            })
        }
        404 => match error.and_then(|e| file_id(e.message.as_deref().unwrap_or_default())) {
            Some(file) => CallError::FileGone { file },
            None => invalid(response.status, error),
        },
        500..=599 if response.header("x-should-retry").is_none_or(|v| !v.trim().eq_ignore_ascii_case("false")) => {
            CallError::Transport(Fault::Provider)
        }
        status => invalid(status, error),
    }
}

/// The limit readings carried by a response's headers.
pub fn readings(response: &Response<'_>) -> Vec<Reading> {
    let Some(read_at) = response.header("date").and_then(|v| DateTime::parse_from_rfc2822(v.trim()).ok()) else { return Vec::new() };
    let read_at = ServerTime::from_unix_millis(read_at.timestamp_millis());
    let source = if (200..300).contains(&response.status) { ReadingSource::CallResponse } else { ReadingSource::LimitError };
    let number = |name: &str| response.header(name).and_then(|v| v.trim().parse::<u64>().ok());
    METERS
        .iter()
        .filter_map(|meter| {
            let limit = number(&format!("anthropic-ratelimit-{meter}-limit"))?;
            let remaining = number(&format!("anthropic-ratelimit-{meter}-remaining"))?;
            let full_in = response
                .header(&format!("anthropic-ratelimit-{meter}-reset"))
                .and_then(|v| DateTime::parse_from_rfc3339(v.trim()).ok())
                .map(|at| ServerTime::from_unix_millis(at.timestamp_millis()))
                .map(|at| read_at.until(at).unwrap_or(Duration::ZERO));
            let meter = MeterId::new(*meter).ok()?;
            Reading::new(meter, Reported::Remaining { remaining, limit }, Refill::Continuous { full_in }, read_at, source).ok()
        })
        .collect()
}

/// The provider's message, cleaned: control characters turned into spaces, words that hold
/// `sk-ant-` replaced with `[removed]`, cut to [`MAX_MESSAGE`] characters, and led by the error
/// type.
pub(crate) fn clean_message(kind: &str, message: &str) -> String {
    let text: String = format!("{kind}: {message}").chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let mut out = String::with_capacity(text.len());
    for (i, word) in text.split(' ').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(if word.contains("sk-ant-") { "[removed]" } else { word });
    }
    if let Some((cut, _)) = out.char_indices().nth(MAX_MESSAGE) {
        out.truncate(cut);
    }
    out
}

fn invalid(status: u16, error: Option<&Error<'_>>) -> CallError {
    let message = match error {
        Some(e) => clean_message(&e.kind, e.message.as_deref().unwrap_or_default()),
        None => "the provider gave no explanation".to_owned(),
    };
    CallError::Invalid { status: Some(status), message }
}

/// The first file id in `message`: `file_` followed by letters, digits, `_` or `-`.
fn file_id(message: &str) -> Option<String> {
    let start = message.find("file_")?;
    let rest = message.get(start..)?;
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).unwrap_or(rest.len());
    let id = rest.get(..end)?;
    (id.len() > "file_".len()).then(|| id.to_owned())
}

#[derive(Deserialize)]
struct Body<'a> {
    #[serde(borrow)]
    error: Option<Error<'a>>,
}

#[derive(Deserialize)]
struct Error<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow)]
    message: Option<Cow<'a, str>>,
    details: Option<Details>,
}

#[derive(Deserialize)]
struct Details {
    error_code: Option<String>,
}
