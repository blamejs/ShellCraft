//! Reading a redirect: from the browser's request to the loopback listener, or from what the user
//! pasted.

use std::borrow::Cow;

use zeroize::Zeroizing;

use crate::error::{Error, ErrorCode};
use crate::secret::{AuthorizationCode, State, hidden};
use crate::text::{all_in, is_vschar};

/// The longest request head the loopback listener reads, in bytes. A longer one is refused.
pub const MAX_REQUEST_HEAD: usize = 8 * 1024;

/// The longest pasted input accepted, in bytes, before surrounding whitespace is removed.
pub const MAX_PASTE_LEN: usize = 8 * 1024;

/// The longest authorization code accepted, in bytes.
const MAX_CODE: usize = 4096;

/// The `code`, `state` and `error` parameters of a redirect, not yet checked against a flow.
pub struct Callback {
    code: Option<Zeroizing<String>>,
    state: Option<Zeroizing<String>>,
    error: Option<Zeroizing<String>>,
}

impl Callback {
    /// The redirect's `error` value, when it carries a well-formed one. It is not tied to a flow
    /// until the redirect's `state` has been checked.
    pub fn error(&self) -> Option<ErrorCode> {
        self.error.as_deref().and_then(|error| ErrorCode::parse(error))
    }

    /// Checks the redirect against a flow's `state` and returns its code.
    ///
    /// The `state` is checked first, so a redirect that does not belong to the flow ends with
    /// [`Error::MissingState`] or [`Error::StateMismatch`] whatever else it carries.
    pub(crate) fn accept(self, state: &State) -> Result<AuthorizationCode, Error> {
        let Some(given) = self.state.as_deref() else { return Err(Error::MissingState) };
        if !state.matches(given) {
            return Err(Error::StateMismatch);
        }
        if let Some(error) = self.error.as_deref() {
            return Err(ErrorCode::parse(error).map_or(Error::Malformed, Error::Denied));
        }
        match self.code {
            None => Err(Error::MissingCode),
            Some(code) if code.is_empty() => Err(Error::MissingCode),
            Some(code) if all_in(&code, MAX_CODE, is_vschar) => Ok(AuthorizationCode::new(code)),
            Some(_) => Err(Error::Malformed),
        }
    }
}

/// Reads the `code`, `state` and `error` parameters of a query string. A repeated one is refused,
/// so a redirect cannot carry two codes or two `state` values.
fn parse_query(query: &str) -> Result<Callback, Error> {
    let mut callback = Callback { code: None, state: None, error: None };
    for (name, value) in form_urlencoded::parse(query.as_bytes()) {
        let (name, value) = (QueryField::from(name), QueryField::from(value));
        let slot = match name.as_str() {
            "code" => &mut callback.code,
            "state" => &mut callback.state,
            "error" => &mut callback.error,
            _ => continue,
        };
        if slot.is_some() {
            return Err(Error::Malformed);
        }
        *slot = Some(value.into_secret());
    }
    Ok(callback)
}

/// A query field borrows from the input or clears its owned string when dropped.
enum QueryField<'a> {
    Borrowed(&'a str),
    Owned(Zeroizing<String>),
}

impl<'a> From<Cow<'a, str>> for QueryField<'a> {
    fn from(value: Cow<'a, str>) -> Self {
        match value {
            Cow::Borrowed(value) => Self::Borrowed(value),
            Cow::Owned(value) => Self::Owned(Zeroizing::new(value)),
        }
    }
}

impl QueryField<'_> {
    fn as_str(&self) -> &str {
        match self {
            Self::Borrowed(value) => value,
            Self::Owned(value) => value.as_str(),
        }
    }

    fn into_secret(self) -> Zeroizing<String> {
        match self {
            Self::Borrowed(value) => hidden(value),
            Self::Owned(value) => value,
        }
    }
}

/// Checks whether any `state` parameter in the query matches the flow's state.
fn holds_state(query: &str, state: &State) -> bool {
    form_urlencoded::parse(query.as_bytes()).any(|(name, value)| {
        let (name, value) = (QueryField::from(name), QueryField::from(value));
        name.as_str() == "state" && state.matches(value.as_str())
    })
}

/// Reads the request head the browser sent to the loopback listener.
///
/// Returns `Ok(None)` for a well-formed `GET` request for another path, such as the browser's
/// request for a site icon, and [`Error::Malformed`] for anything that is not a well-formed
/// `GET` request: a head longer than [`MAX_REQUEST_HEAD`], another method, a request target that
/// is not a path, or a request line with control or non-ASCII characters. The path is compared
/// as sent, without decoding.
pub fn parse_callback(head: &[u8], path: &str) -> Result<Option<Callback>, Error> {
    if head.len() > MAX_REQUEST_HEAD {
        return Err(Error::Malformed);
    }
    let Some(end) = head.windows(2).position(|pair| pair == b"\r\n") else { return Err(Error::Malformed) };
    let Ok(line) = std::str::from_utf8(&head[..end]) else { return Err(Error::Malformed) };
    if !line.bytes().all(|byte| (0x20..0x7f).contains(&byte)) {
        return Err(Error::Malformed);
    }
    let mut parts = line.split(' ');
    let (Some("GET"), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(Error::Malformed);
    };
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1") || !target.starts_with('/') || target.contains('#') {
        return Err(Error::Malformed);
    }
    let (target_path, query) = target.split_once('?').unwrap_or((target, ""));
    if target_path != path {
        return Ok(None);
    }
    parse_query(query).map(Some)
}

/// Reads what the user pasted, recognized in this order:
///
/// 1. A URL (`http://` or `https://`): the `code`, `state` and `error` parameters of its query.
///    A `?` after the first `#` is part of the fragment. When the URL has no query and the part
///    after its last `#` is `state`, it is read as in 3 instead, so a code such as `https://abc`
///    can be pasted with its `state`.
/// 2. A query string: input with a `code`, `state` or `error` field at the start or after an `&`.
///    Field names may be percent-encoded. If the final `#` is followed by `state` and no `state`
///    field matches it, the input is read as in 3. This allows a code such as `code=abc` or
///    `abc&error=d` to be pasted with its `state`.
/// 3. A code and its `state` joined by `#`, split at the last `#`, so the code may hold any
///    character RFC 6749 allows, spaces, `?`, `&` and `=` included.
/// 4. A code alone, which [`Callback::accept`] refuses for want of a `state`.
///
/// Surrounding whitespace is removed. Remaining control characters and non-ASCII are refused.
pub(crate) fn parse_pasted(input: &str, state: &State) -> Result<Callback, Error> {
    if input.len() > MAX_PASTE_LEN {
        return Err(Error::Malformed);
    }
    let input = input.trim();
    if input.is_empty() {
        return Err(Error::MissingCode);
    }
    if !input.bytes().all(is_vschar) {
        return Err(Error::Malformed);
    }
    let joined = input.rsplit_once('#');
    let ends_in_state = || joined.is_some_and(|(_, given)| state.matches(given));
    if ["http://", "https://"].iter().any(|scheme| input.get(..scheme.len()).is_some_and(|start| start.eq_ignore_ascii_case(scheme))) {
        let query = before_fragment(input).split_once('?').map(|(_, query)| query);
        if query.is_some() || !ends_in_state() {
            return parse_query(query.unwrap_or_default());
        }
    } else if has_callback_field(input) {
        let query = before_fragment(input);
        if !ends_in_state() || holds_state(query, state) {
            return parse_query(query);
        }
    }
    if let Some((code, given)) = joined {
        return Ok(Callback { code: Some(hidden(code)), state: Some(hidden(given)), error: None });
    }
    Ok(Callback { code: Some(hidden(input)), state: None, error: None })
}

/// Recognizes explicit name-value fields without decoding their values.
fn has_callback_field(input: &str) -> bool {
    input.split('&').filter_map(|field| field.split_once('=')).any(|(name, _)| {
        form_urlencoded::parse(name.as_bytes()).next().is_some_and(|(name, _)| matches!(QueryField::from(name).as_str(), "code" | "state" | "error"))
    })
}

/// The part of a URL or query before its fragment.
fn before_fragment(text: &str) -> &str {
    text.split('#').next().unwrap_or_default()
}
