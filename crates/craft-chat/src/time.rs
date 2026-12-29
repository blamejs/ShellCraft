//! [`ServerTime`]: a point in time on the provider's clock.

use std::borrow::Cow;
use std::time::Duration;

use jiff::fmt::rfc2822::DateTimeParser;
use serde::{Deserialize, Serialize};

/// The longest HTTP date [`ServerTime::from_http_date`] reads, in bytes, with its comments.
pub const MAX_HTTP_DATE: usize = 256;

/// Reads the dates of the Internet Message Format.
static MAIL_DATE: DateTimeParser = DateTimeParser::new();

/// A point in time on the provider's clock, in whole milliseconds since the Unix epoch (UTC).
///
/// Readings and limits carry the provider's time as reported, never the local clock. Converting
/// it to a local time, and to a calendar date, is the caller's job.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ServerTime(i64);

impl ServerTime {
    /// The time `millis` milliseconds after the Unix epoch.
    pub const fn from_unix_millis(millis: i64) -> Self {
        Self(millis)
    }

    /// The time in an HTTP header that holds a date, such as `Date` or `Retry-After`, or `None`
    /// when it cannot be read.
    ///
    /// It reads the three forms every HTTP recipient must accept
    /// (https://www.rfc-editor.org/rfc/rfc9110#section-5.6.7): `Sun, 06 Nov 1994 08:49:37 GMT`,
    /// `Sunday, 06-Nov-94 08:49:37 GMT` and `Sun Nov  6 08:49:37 1994`. It also reads the other
    /// dates of the Internet Message Format (https://www.rfc-editor.org/rfc/rfc5322#section-3.3),
    /// with comments in parentheses anywhere between their parts.
    ///
    /// A date is refused when its weekday does not match it, its offset is 24 hours or more, or
    /// its zone is a name other than `UT`, `GMT`, `Z`, `EST`, `EDT`, `CST`, `CDT`, `MST`, `MDT`,
    /// `PST`, `PDT` or a one-letter military zone other than `J` (any case). A two-digit year from
    /// 50 to 99 is in the 1900s and any other in the 2000s, as RFC 5322 reads it, since this crate
    /// has no clock to compare the year with. Text longer than [`MAX_HTTP_DATE`] bytes, spaces
    /// around it left out, is not read.
    pub fn from_http_date(text: &str) -> Option<Self> {
        let text = text.trim_ascii();
        if text.len() > MAX_HTTP_DATE {
            return None;
        }
        let text = without_comments(text)?;
        let normalized = obsolete_http_date(&text);
        let text = normalized.as_deref().unwrap_or(&text);
        let date = MAIL_DATE.parse_zoned_datetime(text).ok()?;
        (known_zone(text) && date.offset().seconds().abs() < 24 * 60 * 60).then(|| Self(date.timestamp().as_millisecond()))
    }

    /// Milliseconds since the Unix epoch.
    pub const fn unix_millis(self) -> i64 {
        self.0
    }

    /// The time `after` later, rounded up to the next whole millisecond, or `None` when it does
    /// not fit.
    pub fn checked_add(self, after: Duration) -> Option<Self> {
        let millis = i64::try_from(ceil_millis(after)).ok()?;
        self.0.checked_add(millis).map(Self)
    }

    /// How long from `self` until `later`, or `None` when `later` is not after `self`.
    pub fn until(self, later: Self) -> Option<Duration> {
        let gap = later.0.checked_sub(self.0)?;
        u64::try_from(gap).ok().filter(|&ms| ms > 0).map(Duration::from_millis)
    }
}

/// `text` with a space in place of each comment, or `None` when a parenthesis has no partner. A
/// comment may hold other comments, and a backslash in it quotes the next character.
fn without_comments(text: &str) -> Option<Cow<'_, str>> {
    if memchr::memchr2(b'(', b')', text.as_bytes()).is_none() {
        return Some(Cow::Borrowed(text));
    }
    let mut out = String::with_capacity(text.len());
    let mut depth = 0_usize;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '(' => {
                if depth == 0 {
                    out.push(' ');
                }
                depth += 1;
            }
            ')' => depth = depth.checked_sub(1)?,
            '\\' if depth > 0 => {
                chars.next();
            }
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    (depth == 0).then_some(Cow::Owned(out))
}

/// The Internet Message Format date for `text` in one of HTTP's two obsolete forms,
/// `Sunday, 06-Nov-94 08:49:37 GMT` or `Sun Nov  6 08:49:37 1994`, or `None` when it has the
/// layout of neither. The numbers and the month are not checked here.
fn obsolete_http_date(text: &str) -> Option<String> {
    let mut words = text.split_ascii_whitespace();
    match (words.next()?, words.next()?, words.next()?, words.next()?, words.next(), words.next()) {
        (day, date, time, zone, None, None) if time.len() == 8 && zone.eq_ignore_ascii_case("GMT") => {
            let day = day.strip_suffix(',')?;
            let full = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
            let day = full.iter().find(|name| name.eq_ignore_ascii_case(day))?.get(..3)?;
            let (number, rest) = date.split_once('-')?;
            let (month, year) = rest.split_once('-')?;
            (number.len() == 2 && year.len() == 2).then(|| format!("{day}, {number} {month} {year} {time} GMT"))
        }
        (day, month, number, time, Some(year), None) if day.len() == 3 && time.len() == 8 && year.len() == 4 => {
            Some(format!("{day}, {number} {month} {year} {time} GMT"))
        }
        _ => None,
    }
}

/// Whether the zone of `text`, its last word, is a numeric offset or one of the names
/// [`ServerTime::from_http_date`] lists. jiff reads every other alphabetic zone of three to five
/// letters as UTC.
fn known_zone(text: &str) -> bool {
    let zone = text.split_ascii_whitespace().next_back().unwrap_or("");
    let name = zone.split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or("");
    name.is_empty()
        || ["ut", "gmt", "z", "est", "edt", "cst", "cdt", "mst", "mdt", "pst", "pdt"].iter().any(|known| name.eq_ignore_ascii_case(known))
        || (name.len() == 1 && !name.eq_ignore_ascii_case("j"))
}

/// `d` in milliseconds, rounded up, so a wait is never cut short.
pub(crate) fn ceil_millis(d: Duration) -> u128 {
    d.as_millis() + u128::from(!d.subsec_nanos().is_multiple_of(1_000_000))
}
