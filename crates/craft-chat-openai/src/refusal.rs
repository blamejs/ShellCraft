//! Refused calls and rate-limit readings.
//!
//! # Refused calls
//!
//! A refused call carries a status and, usually, a JSON body `{"error": {"message": ...,
//! "type": ..., "param": ..., "code": ...}}`
//! (https://developers.openai.com/api/docs/guides/error-codes). A ChatGPT plan sign-in can also be
//! refused before the request starts with a body such as `{"detail": "..."}`, whose text is not a
//! stable code (https://developers.openai.com/siwc/token-sharing-open-source/errors-and-recovery).
//! [`classify`] reads them as follows:
//!
//! | Response | Error |
//! |----------|-------|
//! | 401 | [`CallError::Unauthorized`] |
//! | 429 whose type is `insufficient_quota` or whose code is a quota, usage, billing or spend limit (see [`is_quota_code`]) | a lasting [`Limit`] on the whole account that ends after `Retry-After` or [`NO_RETRY_AFTER`], whichever is longer |
//! | Any other 429 with a `Retry-After` of 60 seconds or less | a brief [`Limit`] that ends after `Retry-After` |
//! | Any other 429 with a longer `Retry-After` | a lasting [`Limit`] on the whole account that ends after `Retry-After` |
//! | 429 without `Retry-After` of type `rate_limit_error` or code `slow_down` | a brief [`Limit`] that ends after [`BRIEF_WITHOUT_RETRY_AFTER`] |
//! | Any other 429 without `Retry-After` | a lasting [`Limit`] on the whole account that ends after [`NO_RETRY_AFTER`] |
//! | 404 whose message names a file id (`file-...`), or any other 4xx whose message names one and holds one of [`MISSING_WORDS`] | [`CallError::FileGone`] |
//! | 5xx | [`CallError::Transport`] with [`Fault::Provider`] |
//! | anything else | [`CallError::Invalid`] with the status and the provider's message |
//!
//! The error-code page lists the quota, spend and usage-limit codes and says that retrying them
//! does not restore access; the plan sign-in page adds `subscription_sharing_usage_limit_exceeded`
//! and says not to infer a reset time from it. The rate-limit page
//! (https://developers.openai.com/api/docs/guides/rate-limits) says `Retry-After` is the least
//! number of seconds to wait, that it comes with temporary limits, and that a `slow_down` 429 may
//! come without it. The page's retry examples read `Retry-After` as a number of seconds or as an
//! HTTP date, and stop on `billing_hard_limit_reached` as on `insufficient_quota`. This crate reads
//! a number of seconds, fractions included, and an HTTP date, measured from the response's `date`
//! header. The
//! 60-second line between a brief and a lasting limit, the 10 minutes of [`NO_RETRY_AFTER`], the 2
//! seconds of [`BRIEF_WITHOUT_RETRY_AFTER`], [`MISSING_WORDS`], and the rule that a file id holds a
//! digit or a capital letter after `file-` are this crate's own. No limit names a meter, since the
//! documented errors name none.
//!
//! The provider's message is kept for [`CallError::Invalid`], after its code (or its type, or
//! `detail` for a body without an error object) and followed by the parameter it names, once
//! control characters are turned into spaces, any word that holds an API key (`sk-` at the start
//! of a word part) or a JSON Web Token (`eyJ` at the start of a word part) is replaced with
//! `[removed]`, and it is cut to [`MAX_MESSAGE`] characters.
//!
//! # Streamed failures
//!
//! A reply can also fail after its status: a `response.failed` event, or an `error` event, carries
//! a code and a message. A usage-limit code there is a lasting limit on the account, as the plan
//! sign-in page describes. `slow_down` and `rate_limit_exceeded` mark no account, since nothing
//! after the status ties them to one. `image_file_not_found` with a file id in its message is
//! [`CallError::FileGone`]. The documented codes of a request the provider will not serve
//! ([`INVALID_CODES`] and [`RESPONSE_INVALID_CODES`]), and any error that names a parameter, are
//! [`CallError::Invalid`]. The rest, `server_error` and `vector_store_timeout` among them, are
//! provider faults.
//!
//! # Readings
//!
//! [`readings`] reads the documented `x-ratelimit-{limit,remaining,reset}-{requests,tokens,
//! project-tokens}` headers of any response. Each family with a limit above 0 and a remaining
//! count becomes a [`Reading`] of the meter `requests`, `tokens` or `project-tokens`. Each `-reset`
//! header gives the time until the limit is back to its initial state, as a duration such as
//! `1s`, `6m0s` or `20ms`, so each meter is a bucket that is full again after that time. The
//! reading is taken at the response's `date` header, so a response without a valid `date` header
//! yields no readings. Headers that are missing or cannot be read leave their meter out.

use std::borrow::Cow;
use std::time::Duration;

use craft_chat::{CallError, Fault, Limit, MeterId, Reading, ReadingSource, Refill, Reported, Response, ServerTime};
use jiff::Timestamp;
use jiff::fmt::rfc2822::DateTimeParser;
use serde::Deserialize;
use serde_json::value::RawValue;

/// Reads the RFC 2822 `date` and `Retry-After` headers.
static RFC2822: DateTimeParser = DateTimeParser::new();

/// How long an account is left alone after a quota refusal, or a 429 that gives no `Retry-After`
/// and no sign that it is brief.
pub const NO_RETRY_AFTER: Duration = Duration::from_secs(10 * 60);

/// The longest `Retry-After` of a brief limit.
pub const BRIEF_LIMIT: Duration = Duration::from_secs(60);

/// The wait of a brief limit whose 429 gives no `Retry-After`.
pub const BRIEF_WITHOUT_RETRY_AFTER: Duration = Duration::from_secs(2);

/// The most characters kept of the provider's message.
pub const MAX_MESSAGE: usize = 1024;

/// The meters read from the `x-ratelimit-*-<name>` headers.
pub const METERS: [&str; 3] = ["requests", "tokens", "project-tokens"];

/// The phrases that mark a refusal other than a 404 as one for a file the provider no longer has.
pub const MISSING_WORDS: [&str; 5] = ["not found", "expired", "does not exist", "no longer", "deleted"];

/// The codes of a streamed failure that means the request is refused as it is, so sending it again
/// would fail again (https://developers.openai.com/siwc/token-sharing-open-source/errors-and-recovery).
pub const INVALID_CODES: [&str; 5] = [
    "subscription_sharing_unsupported_capability",
    "subscription_sharing_user_not_eligible",
    "subscription_sharing_route_not_supported",
    "chatpass_v2_scope_not_authorized",
    "chatpass_v2_invalid_authorization_context",
];

/// The codes of a failed response that mean the request, its content or its images cannot be
/// served as they are, from the `error.code` values the Responses API reference lists
/// (https://developers.openai.com/api/reference/resources/responses/streaming-events). The other
/// listed codes, `server_error`, `rate_limit_exceeded` and `vector_store_timeout`, may pass.
pub const RESPONSE_INVALID_CODES: [&str; 18] = [
    "invalid_prompt",
    "data_residency_mismatch",
    "bio_policy",
    "misalignment_policy_violation",
    "invalid_image",
    "invalid_image_format",
    "invalid_base64_image",
    "invalid_image_url",
    "image_too_large",
    "image_too_small",
    "image_parse_error",
    "image_content_policy_violation",
    "invalid_image_mode",
    "image_file_too_large",
    "unsupported_image_media_type",
    "empty_image_file",
    "failed_to_download_image",
    "image_file_not_found",
];

/// The code of a streamed failure that means the sign-in was not accepted.
pub const UNAUTHORIZED_CODE: &str = "subscription_sharing_invalid_user";

/// Whether `code` names a quota, usage, billing or spend limit that retrying does not lift:
/// `insufficient_quota`, `credit_balance_exhausted`, `billing_hard_limit_reached`, and every code ending in
/// `_usage_limit_exceeded` or `_spend_limit_exceeded`, such as
/// `subscription_sharing_usage_limit_exceeded` and `project_spend_limit_exceeded`.
pub fn is_quota_code(code: &str) -> bool {
    matches!(code, "insufficient_quota" | "credit_balance_exhausted" | "billing_hard_limit_reached")
        || code.ends_with("_usage_limit_exceeded")
        || code.ends_with("_spend_limit_exceeded")
}

/// The error for a response whose status is not a success.
pub fn classify(response: &Response<'_>) -> CallError {
    let body: Option<Body<'_>> = serde_json::from_slice(response.body).ok();
    let error = body.as_ref().and_then(|b| b.error).and_then(Error::read);
    let error = error.as_ref();
    let detail = body.as_ref().and_then(|b| text(b.detail));
    let detail = detail.as_deref();
    let message = error.and_then(|e| e.message.as_deref()).or(detail).unwrap_or_default();
    let code = error.and_then(|e| e.code.as_deref());
    let kind = error.and_then(|e| e.kind.as_deref());
    match response.status {
        401 => return CallError::Unauthorized,
        429 => {
            let quota = kind == Some("insufficient_quota") || code.is_some_and(is_quota_code);
            let brief = kind == Some("rate_limit_error") || code == Some("slow_down");
            return CallError::Limited(match (quota, retry_after(response)) {
                (true, wait) => Limit::lasting(Vec::new(), None, Some(wait.map_or(NO_RETRY_AFTER, |wait| wait.max(NO_RETRY_AFTER)))),
                (false, Some(wait)) if wait <= BRIEF_LIMIT => Limit::brief(wait),
                (false, Some(wait)) => Limit::lasting(Vec::new(), None, Some(wait)),
                (false, None) if brief => Limit::brief(BRIEF_WITHOUT_RETRY_AFTER),
                (false, None) => Limit::lasting(Vec::new(), None, Some(NO_RETRY_AFTER)),
            });
        }
        status @ 400..=499 if status == 404 || says_missing(message) => {
            if let Some(file) = file_id(message) {
                return CallError::FileGone { file };
            }
        }
        500..=599 => return CallError::Transport(Fault::Provider),
        _ => {}
    }
    let label = match (code, kind, error) {
        (Some(code), _, _) => code,
        (None, Some(kind), _) => kind,
        (None, None, Some(_)) => "error",
        (None, None, None) if detail.is_some() => "detail",
        (None, None, None) => {
            return CallError::Invalid { status: Some(response.status), message: "the provider gave no explanation".to_owned() };
        }
    };
    let param = error.and_then(|e| e.param.as_deref());
    CallError::Invalid { status: Some(response.status), message: clean_message(label, message, param) }
}

/// The error for a reply that failed after its status, from the failure's `code` and `message`.
/// `named_param` is true when the failure names the request parameter it is about.
pub(crate) fn stream_error(code: Option<&str>, message: &str, named_param: bool) -> CallError {
    if let Some(file) = code.filter(|code| *code == "image_file_not_found").and_then(|_| file_id(message)) {
        return CallError::FileGone { file };
    }
    match code {
        Some(code) if is_quota_code(code) => CallError::Limited(Limit::lasting(Vec::new(), None, Some(NO_RETRY_AFTER))),
        Some("slow_down" | "rate_limit_exceeded") => CallError::Limited(Limit::unattributed(None)),
        Some(UNAUTHORIZED_CODE) => CallError::Unauthorized,
        Some(code) if named_param || INVALID_CODES.contains(&code) || RESPONSE_INVALID_CODES.contains(&code) => {
            CallError::Invalid { status: None, message: clean_message(code, message, None) }
        }
        None if named_param => CallError::Invalid { status: None, message: clean_message("error", message, None) },
        // `server_error`, `vector_store_timeout`, the codes for a service that is briefly
        // unavailable, and codes added later.
        _ => CallError::Transport(Fault::Provider),
    }
}

/// The `Retry-After` header as a wait: a whole or fractional number of seconds, or an HTTP date
/// measured from the response's `date` header. A date at or before `date` is no wait; a date
/// without a readable `date` header is not read.
fn retry_after(response: &Response<'_>) -> Option<Duration> {
    let hint = response.header("retry-after")?.trim();
    if let Ok(seconds) = hint.parse::<f64>() {
        if seconds.is_sign_negative() {
            return None;
        }
        return Duration::try_from_secs_f64(seconds).ok();
    }
    let at = rfc2822(hint)?;
    let sent = rfc2822(response.header("date")?.trim())?;
    Some(Duration::try_from(at.duration_since(sent)).unwrap_or(Duration::ZERO))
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
            let limit = number(&format!("x-ratelimit-limit-{meter}"))?;
            let remaining = number(&format!("x-ratelimit-remaining-{meter}"))?;
            let full_in = response.header(&format!("x-ratelimit-reset-{meter}")).and_then(duration);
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

/// `at` in whole milliseconds since the Unix epoch, rounded down.
fn server_time(at: Timestamp) -> Option<ServerTime> {
    i64::try_from(at.as_nanosecond().div_euclid(1_000_000)).ok().map(ServerTime::from_unix_millis)
}

/// A duration written as numbers, each followed by its unit (`h`, `m`, `s`, `ms`, `us`, `µs` or
/// `ns`), such as `6m0s`, `1.5s` or `20ms`. Anything else is `None`.
fn duration(text: &str) -> Option<Duration> {
    let mut rest = text.trim();
    if rest.is_empty() {
        return None;
    }
    // Each part is rounded to whole nanoseconds, so `1.5s20ms` is exactly 1,520 ms.
    let mut nanos = 0_u64;
    while !rest.is_empty() {
        let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
        let value: f64 = rest.get(..end).filter(|n| !n.is_empty())?.parse().ok()?;
        rest = rest.get(end..)?;
        let (unit, len) = [("ms", 1e6), ("us", 1e3), ("µs", 1e3), ("ns", 1.0), ("h", 3600e9), ("m", 60e9), ("s", 1e9)]
            .iter()
            .find(|(name, _)| rest.starts_with(name))
            .map(|&(name, unit)| (unit, name.len()))?;
        let part = (value * unit).round();
        if !(0.0..u64::MAX as f64).contains(&part) {
            return None;
        }
        nanos = nanos.checked_add(part as u64)?;
        rest = rest.get(len..)?;
    }
    Some(Duration::from_nanos(nanos))
}

/// The provider's message, cleaned: led by `label`, followed by the parameter it names, control
/// characters turned into spaces, words that hold a key or a token replaced with `[removed]`, and
/// cut to [`MAX_MESSAGE`] characters.
pub(crate) fn clean_message(label: &str, message: &str, param: Option<&str>) -> String {
    let text = match param {
        Some(param) => format!("{label}: {message} (parameter: {param})"),
        None => format!("{label}: {message}"),
    };
    let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let mut out = String::with_capacity(text.len());
    for (i, word) in text.split(' ').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(if secret(word) { "[removed]" } else { word });
    }
    if let Some((cut, _)) = out.char_indices().nth(MAX_MESSAGE) {
        out.truncate(cut);
    }
    out
}

/// Whether `word` holds `sk-` or `eyJ` at its start or after a character that is not a letter or
/// digit: the start of an API key or of a JSON Web Token. `task-1` does not.
fn secret(word: &str) -> bool {
    ["sk-", "eyJ"].iter().any(|prefix| {
        word.match_indices(prefix)
            .any(|(at, _)| word.get(..at).is_some_and(|before| !before.chars().next_back().is_some_and(|c| c.is_alphanumeric())))
    })
}

/// Whether `message` says that something is missing: it holds one of [`MISSING_WORDS`], in any
/// case.
fn says_missing(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    MISSING_WORDS.iter().any(|word| message.contains(word))
}

/// The first file id in `message`: a word that starts with `file-`, followed by letters, digits,
/// `_` or `-`, and holds a digit or a capital letter after the prefix. A word starts the text or
/// follows a character that cannot be part of an id, such as a space, a quote or a colon. Words
/// such as `file-id` hold neither, so they are not ids.
fn file_id(message: &str) -> Option<String> {
    let id_char = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    message.match_indices("file-").find_map(|(start, _)| {
        if message.get(..start)?.chars().next_back().is_some_and(id_char) {
            return None;
        }
        let rest = message.get(start..)?;
        let id = rest.get(..rest.find(|c: char| !id_char(c)).unwrap_or(rest.len()))?;
        let suffix = id.get("file-".len()..)?;
        suffix.chars().any(|c| c.is_ascii_digit() || c.is_ascii_uppercase()).then(|| id.to_owned())
    })
}

/// A refusal body. Each field is read on its own, so a field of an unexpected JSON type, such as a
/// numeric `code`, is left out without losing the others.
#[derive(Deserialize)]
struct Body<'a> {
    #[serde(borrow)]
    error: Option<&'a RawValue>,
    #[serde(borrow)]
    detail: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct WireError<'a> {
    #[serde(rename = "type", borrow)]
    kind: Option<&'a RawValue>,
    #[serde(borrow)]
    message: Option<&'a RawValue>,
    #[serde(borrow)]
    param: Option<&'a RawValue>,
    #[serde(borrow)]
    code: Option<&'a RawValue>,
}

/// The string fields of a refusal's `error` object.
struct Error<'a> {
    kind: Option<Cow<'a, str>>,
    message: Option<Cow<'a, str>>,
    param: Option<Cow<'a, str>>,
    code: Option<Cow<'a, str>>,
}

impl<'a> Error<'a> {
    /// The `error` object of a refusal body, or `None` when it is not an object.
    fn read(raw: &'a RawValue) -> Option<Self> {
        let wire: WireError<'a> = serde_json::from_str(raw.get()).ok()?;
        Some(Self { kind: text(wire.kind), message: text(wire.message), param: text(wire.param), code: text(wire.code) })
    }
}

/// The string a JSON value holds, or `None` when it is not a string.
fn text(raw: Option<&RawValue>) -> Option<Cow<'_, str>> {
    serde_json::from_str::<Cow<'_, str>>(raw?.get()).ok()
}
