//! The provider data a flow runs on.

use std::net::{Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use crate::error::{Error, Field};
use crate::text::{all_in, is_nqchar, is_path_and_query, is_vschar};

/// The longest URL, client id or parameter value accepted, in bytes.
const MAX_VALUE: usize = 2048;

/// The most scopes or extra parameters accepted.
const MAX_ITEMS: usize = 64;

/// Parameters the flow sets itself, which an extra parameter cannot replace.
const RESERVED: [&str; 7] = ["response_type", "client_id", "redirect_uri", "scope", "state", "code_challenge", "code_challenge_method"];

/// Fields of the token request's body, which the token endpoint's query cannot repeat (RFC 6749
/// section 3.2).
const TOKEN_FIELDS: [&str; 5] = ["grant_type", "code", "redirect_uri", "client_id", "code_verifier"];

/// A provider's authorization and token endpoints, client id, scopes, and any extra parameters
/// its authorization request needs. Both endpoints must be `https` URLs without a fragment, with
/// characters outside RFC 3986 percent-encoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    authorize_url: String,
    token_url: String,
    client_id: String,
    scopes: Vec<String>,
    extra: Vec<(String, String)>,
}

impl Endpoints {
    /// Checks the provider data and keeps it.
    ///
    /// Each scope must be a scope token of RFC 6749 section 3.3. Neither the authorization
    /// endpoint's own query nor an extra parameter may hold a parameter the flow sets itself
    /// (`response_type`, `client_id`, `redirect_uri`, `scope`, `state`, `code_challenge` or
    /// `code_challenge_method`), and no parameter may appear twice. An extra parameter must have a
    /// name and value without control characters. The token endpoint's query may not hold a field
    /// the token request sends in its body.
    pub fn new(authorize_url: &str, token_url: &str, client_id: &str, scopes: &[&str], extra: &[(&str, &str)]) -> Result<Self, Error> {
        check_url(authorize_url, Field::AuthorizeUrl)?;
        let present = query_names(authorize_url);
        if present.iter().any(|name| RESERVED.contains(&name.as_str())) {
            return Err(Error::Invalid(Field::AuthorizeUrl));
        }
        check_token_url(token_url)?;
        check_client_id(client_id)?;
        check_scopes(scopes)?;
        let usable = |(name, value): &&(&str, &str)| {
            all_in(name, MAX_VALUE, is_vschar) && value.len() <= MAX_VALUE && value.bytes().all(is_vschar) && !RESERVED.contains(name)
        };
        if extra.len() > MAX_ITEMS || !extra.iter().all(|pair| usable(&pair)) {
            return Err(Error::Invalid(Field::ExtraParam));
        }
        let mut names: Vec<&str> = extra.iter().map(|(name, _)| *name).chain(present.iter().map(String::as_str)).collect();
        names.sort_unstable();
        if names.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(Error::Invalid(Field::ExtraParam));
        }
        Ok(Self {
            authorize_url: authorize_url.to_owned(),
            token_url: token_url.to_owned(),
            client_id: client_id.to_owned(),
            scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
            extra: extra.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect(),
        })
    }

    /// The authorization endpoint.
    pub fn authorize_url(&self) -> &str {
        &self.authorize_url
    }

    /// The token endpoint.
    pub fn token_url(&self) -> &str {
        &self.token_url
    }

    /// The client id.
    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    pub(crate) fn scopes(&self) -> &[String] {
        &self.scopes
    }

    pub(crate) fn extra(&self) -> &[(String, String)] {
        &self.extra
    }
}

/// The decoded parameter names of a URL's query.
fn query_names(url: &str) -> Vec<String> {
    let query = url.split_once('?').map_or("", |(_, query)| query);
    form_urlencoded::parse(query.as_bytes()).map(|(name, _)| name.into_owned()).collect()
}

/// A token endpoint: a URL [`check_url`] accepts whose query holds no field the token request sends
/// in its body.
pub(crate) fn check_token_url(url: &str) -> Result<(), Error> {
    check_form_url(url, Field::TokenUrl, &TOKEN_FIELDS)
}

pub(crate) fn check_form_url(url: &str, field: Field, reserved: &[&str]) -> Result<(), Error> {
    check_url(url, field)?;
    if query_names(url).iter().any(|name| reserved.contains(&name.as_str())) {
        return Err(Error::Invalid(field));
    }
    Ok(())
}

pub(crate) fn check_client_id(client_id: &str) -> Result<(), Error> {
    if all_in(client_id, MAX_VALUE, is_vschar) { Ok(()) } else { Err(Error::Invalid(Field::ClientId)) }
}

pub(crate) fn check_scopes(scopes: &[&str]) -> Result<(), Error> {
    if scopes.len() <= MAX_ITEMS && scopes.iter().all(|scope| all_in(scope, MAX_VALUE, is_nqchar)) {
        Ok(())
    } else {
        Err(Error::Invalid(Field::Scope))
    }
}

/// An `https` URL with a usable host and optional port, no fragment, no user information, and
/// only the characters and percent escapes RFC 3986 allows.
pub(crate) fn check_url(url: &str, field: Field) -> Result<(), Error> {
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(Error::Invalid(field));
    };
    let authority = rest.split(['/', '?']).next().unwrap_or_default();
    let usable = url.len() <= MAX_VALUE && split_authority(authority).is_some() && is_path_and_query(&rest[authority.len()..]);
    if usable { Ok(()) } else { Err(Error::Invalid(field)) }
}

/// Whether a host's last label is a decimal or `0x` hexadecimal number, which makes a browser read
/// the whole host as an IPv4 address (<https://url.spec.whatwg.org/#ends-in-a-number-checker>).
fn ends_in_a_number(host: &str) -> bool {
    let last = host.rsplit('.').next().unwrap_or_default();
    let hex = last.strip_prefix("0x").or_else(|| last.strip_prefix("0X"));
    last.bytes().all(|byte| byte.is_ascii_digit()) || hex.is_some_and(|digits| digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// The host and port of an authority that is a DNS name, an IPv4 address in dotted decimal or a
/// bracketed IPv6 address, with an optional nonzero decimal port. An IPv6 host is returned without
/// its brackets.
pub(crate) fn split_authority(authority: &str) -> Option<(&str, Option<u16>)> {
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, suffix) = rest.split_once(']')?;
        Ipv6Addr::from_str(host).ok()?;
        let port = if suffix.is_empty() { None } else { Some(suffix.strip_prefix(':')?) };
        (host, port)
    } else {
        let (host, port) = authority.split_once(':').map_or((authority, None), |(host, port)| (host, Some(port)));
        if !host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        }) {
            return None;
        }
        if ends_in_a_number(host) && Ipv4Addr::from_str(host).is_err() {
            return None;
        }
        (host, port)
    };
    let port = match port {
        None => None,
        Some(port) if !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) => Some(port.parse::<u16>().ok().filter(|port| *port != 0)?),
        Some(_) => return None,
    };
    Some((host, port))
}
