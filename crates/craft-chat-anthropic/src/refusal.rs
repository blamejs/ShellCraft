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
//! | 429 with a `retry-after` of 60 seconds or less, unless its `error_code` is one of the spend limits' [`SPEND_LIMIT_CODES`] | a brief [`Limit`] that ends after `retry-after` |
//! | Any other 429 with a `retry-after` | a lasting [`Limit`] on the whole account that ends after `retry-after` |
//! | 429 without `retry-after` | a lasting [`Limit`] on the whole account that ends after [`NO_RETRY_AFTER`] |
//! | 400 `invalid_request_error` whose message starts with one of [`SPEND_LIMIT_MESSAGES`] | a lasting [`Limit`] on the whole account that ends after [`NO_RETRY_AFTER`] |
//! | 404 whose message names a file id (`file_...`), or any other 4xx whose message names one and holds one of [`MISSING_WORDS`] | [`CallError::FileGone`] |
//! | 408, 409 and 5xx (529 included), unless `x-should-retry: false`; any other status with `x-should-retry: true` | [`CallError::Transport`] with [`Fault::Provider`] |
//! | anything else | [`CallError::Invalid`] with the status and the provider's message |
//!
//! The rate-limits page (https://platform.claude.com/docs/en/api/rate-limits) says to wait the
//! `retry-after` seconds, that a spend-cap 429 has no `retry-after` and keeps failing until access
//! resumes, that a ramp-up 429 (`ramp_limit_exceeded`) carries a `retry-after`, and that a spend
//! limit the user set returns a 400 whose message starts with one of [`SPEND_LIMIT_MESSAGES`].
//! `retry-after` is read as a number of seconds, fractions included. The errors page
//! (https://platform.claude.com/docs/en/api/errors) says to follow `x-should-retry` when it is
//! present and lists 408 and 409 among the statuses that are retried; the files page
//! (https://platform.claude.com/docs/en/build-with-claude/files) says a request that names an
//! expired file fails before inference without giving its status. The 60-second line between a
//! brief and a lasting limit, the 10 minutes of [`NO_RETRY_AFTER`], [`MISSING_WORDS`], and the
//! rule that a file id holds a digit or a capital letter after `file_` are this crate's own. No limit names a meter,
//! since the documented headers name none.
//!
//! The first matching row decides. `x-should-retry` affects only the last two rows: a rejected
//! credential, a limit or a missing file is reported as such whatever the header says. This crate
//! sends nothing itself, so whether and when to call again is the caller's decision.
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

use craft_chat::{CallError, Fault, Limit, MeterId, Reading, ReadingSource, Refill, Reported, Response, ServerTime};
use jiff::Timestamp;
use jiff::fmt::rfc2822::DateTimeParser;
use serde::Deserialize;

/// Reads the RFC 2822 `date` header.
static RFC2822: DateTimeParser = DateTimeParser::new();

/// How long an account is left alone after a 429 that gives no `retry-after`.
pub const NO_RETRY_AFTER: Duration = Duration::from_secs(10 * 60);

/// The longest `retry-after` of a brief limit.
pub const BRIEF_LIMIT: Duration = Duration::from_secs(60);

/// The most characters kept of the provider's message.
pub const MAX_MESSAGE: usize = 1024;

/// The meters read from the `anthropic-ratelimit-<name>-*` headers.
pub const METERS: [&str; 4] = ["requests", "tokens", "input-tokens", "output-tokens"];

/// The error codes of a 429 that marks a spend limit rather than a rate limit.
pub const SPEND_LIMIT_CODES: [&str; 2] = ["enforced_spend_limit_reached", "contract_spend_limit_reached"];

/// The starts of the message of a 400 sent when usage reaches a spend limit the user set.
pub const SPEND_LIMIT_MESSAGES: [&str; 2] =
    ["You have reached your specified API usage limits", "You have reached your specified workspace API usage limits"];

/// The phrases that mark a refusal other than a 404 as one for a file the provider no longer has.
pub const MISSING_WORDS: [&str; 5] = ["not found", "expired", "does not exist", "no longer", "deleted"];

/// The error for a response whose status is not a success.
pub fn classify(response: &Response<'_>) -> CallError {
    let body: Option<Body<'_>> = serde_json::from_slice(response.body).ok();
    let error = body.as_ref().and_then(|b| b.error.as_ref());
    let message = error.and_then(|e| e.message.as_deref()).unwrap_or_default();
    let code = error.and_then(|e| e.details.as_ref()).and_then(|d| d.error_code.as_deref());
    let retry = match response.header("x-should-retry").map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    };
    match response.status {
        401 => return CallError::Unauthorized,
        429 => {
            let spend_cap = code.is_some_and(|code| SPEND_LIMIT_CODES.contains(&code));
            return CallError::Limited(match retry_after(response) {
                Some(wait) if wait <= BRIEF_LIMIT && !spend_cap => Limit::brief(wait),
                Some(wait) => Limit::lasting(Vec::new(), None, Some(wait)),
                None => Limit::lasting(Vec::new(), None, Some(NO_RETRY_AFTER)),
            });
        }
        400 if error.is_some_and(|e| e.kind == "invalid_request_error") && SPEND_LIMIT_MESSAGES.iter().any(|m| message.starts_with(m)) => {
            return CallError::Limited(Limit::lasting(Vec::new(), None, Some(NO_RETRY_AFTER)));
        }
        status @ 400..=499 if status == 404 || says_missing(message) => {
            if let Some(file) = file_id(message) {
                return CallError::FileGone { file };
            }
        }
        _ => {}
    }
    match (response.status, retry) {
        (408 | 409 | 500..=599, None | Some(true)) | (_, Some(true)) => CallError::Transport(Fault::Provider),
        (status, _) => invalid(status, error),
    }
}

/// The `retry-after` header as a wait: a whole or fractional number of seconds.
fn retry_after(response: &Response<'_>) -> Option<Duration> {
    let seconds: f64 = response.header("retry-after")?.trim().parse().ok()?;
    if seconds.is_sign_negative() {
        return None;
    }
    Duration::try_from_secs_f64(seconds).ok()
}

/// The limit readings carried by a response's headers.
pub fn readings(response: &Response<'_>) -> Vec<Reading> {
    let Some(read_at) = response.header("date").and_then(|v| rfc2822(v.trim())).and_then(server_time) else {
        return Vec::new();
    };
    let source = if (200..300).contains(&response.status) { ReadingSource::CallResponse } else { ReadingSource::LimitError };
    let number = |name: &str| response.header(name).and_then(|v| v.trim().parse::<u64>().ok());
    METERS
        .iter()
        .filter_map(|meter| {
            let limit = number(&format!("anthropic-ratelimit-{meter}-limit"))?;
            let remaining = number(&format!("anthropic-ratelimit-{meter}-remaining"))?;
            let full_in = response
                .header(&format!("anthropic-ratelimit-{meter}-reset"))
                .and_then(|v| rfc3339(v.trim()))
                .and_then(server_time)
                .map(|at| read_at.until(at).unwrap_or(Duration::ZERO));
            let meter = MeterId::new(*meter).ok()?;
            Reading::new(meter, Reported::Remaining { remaining, limit }, Refill::Continuous { full_in }, read_at, source).ok()
        })
        .collect()
}

/// `text` as an RFC 2822 date, or `None` when it does not parse, its offset is 24 hours or more,
/// or its zone is a name other than `UT`, `GMT`, `Z`, `EST`, `EDT`, `CST`, `CDT`, `MST`, `MDT`,
/// `PST`, `PDT` or a one-letter military zone (any case).
fn rfc2822(text: &str) -> Option<Timestamp> {
    let date = RFC2822.parse_zoned_datetime(text).ok()?;
    (known_zone(text) && date.offset().seconds().abs() < 24 * 60 * 60).then(|| date.timestamp())
}

/// Whether the zone of `text`, its last word before any trailing comment, is a numeric offset or
/// one of the names [`rfc2822`] lists. jiff reads every other alphabetic zone of three to five
/// letters as UTC.
fn known_zone(text: &str) -> bool {
    let date = text.split('(').next().unwrap_or("");
    let zone = date.split_ascii_whitespace().next_back().unwrap_or("");
    let name = zone.split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or("");
    name.is_empty()
        || ["ut", "gmt", "z", "est", "edt", "cst", "cdt", "mst", "mdt", "pst", "pdt"].iter().any(|known| name.eq_ignore_ascii_case(known))
        || (name.len() == 1 && !name.eq_ignore_ascii_case("j"))
}

/// `text` as an RFC 3339 date and time: `YYYY-MM-DD`, then `T`, `t` or a space, then `hh:mm:ss`
/// with optional fractional seconds, then `Z`, `z` or an offset `+hh:mm` or `-hh:mm`. This checks
/// that layout and jiff checks the date, the time and the offset. Fractional digits past the
/// ninth are dropped.
pub(crate) fn rfc3339(text: &str) -> Option<Timestamp> {
    let bytes = text.as_bytes();
    let digits = |from: usize, to: usize| bytes.get(from..to).is_some_and(|b| b.iter().all(u8::is_ascii_digit));
    let one_of = |at: usize, allowed: &[u8]| bytes.get(at).is_some_and(|b| allowed.contains(b));
    let layout = digits(0, 4)
        && one_of(4, b"-")
        && digits(5, 7)
        && one_of(7, b"-")
        && digits(8, 10)
        && one_of(10, b"Tt ")
        && digits(11, 13)
        && one_of(13, b":")
        && digits(14, 16)
        && one_of(16, b":")
        && digits(17, 19);
    if !layout {
        return None;
    }
    // Where the offset starts: after the seconds, or after the dot and its digits.
    let zone = match bytes.get(19) {
        Some(b'.') => match bytes.get(20..)?.iter().take_while(|b| b.is_ascii_digit()).count() {
            0 => return None,
            fraction => 20 + fraction,
        },
        _ => 19,
    };
    let offset_ok = match bytes.get(zone..)? {
        [b'Z' | b'z'] => true,
        [b'+' | b'-', h1, h2, b':', m1, m2] => [h1, h2, m1, m2].iter().all(|b| b.is_ascii_digit()) && (*h1, *h2) <= (b'2', b'3') && *m1 <= b'5',
        _ => false,
    };
    if !offset_ok {
        return None;
    }
    // jiff reads at most nine fractional digits.
    if zone <= 29 {
        return text.parse().ok();
    }
    let mut kept = String::with_capacity(29 + (text.len() - zone));
    kept.push_str(text.get(..29)?);
    kept.push_str(text.get(zone..)?);
    kept.parse().ok()
}

/// `at` in whole milliseconds since the Unix epoch, rounded down.
pub(crate) fn server_time(at: Timestamp) -> Option<ServerTime> {
    i64::try_from(at.as_nanosecond().div_euclid(1_000_000)).ok().map(ServerTime::from_unix_millis)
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

/// Whether `message` says that something is missing: it holds one of [`MISSING_WORDS`], in any
/// case.
fn says_missing(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    MISSING_WORDS.iter().any(|word| message.contains(word))
}

/// The first file id in `message`: a word that starts with `file_`, followed by letters, digits,
/// `_` or `-`, and holds a digit or a capital letter after the prefix. A word starts the text or
/// follows a character that cannot be part of an id, such as a space, a quote or a backtick.
/// Parameter names such as `file_id` and `file_ids` hold neither, so they are not ids.
fn file_id(message: &str) -> Option<String> {
    let id_char = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    message.match_indices("file_").find_map(|(start, _)| {
        if message.get(..start)?.chars().next_back().is_some_and(id_char) {
            return None;
        }
        let rest = message.get(start..)?;
        let id = rest.get(..rest.find(|c: char| !id_char(c)).unwrap_or(rest.len()))?;
        let suffix = id.get("file_".len()..)?;
        suffix.chars().any(|c| c.is_ascii_digit() || c.is_ascii_uppercase()).then(|| id.to_owned())
    })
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
