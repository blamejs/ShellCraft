//! The provider data a flow runs on.

use std::net::Ipv6Addr;
use std::str::FromStr;

use crate::error::{Error, Field};
use crate::text::{all_in, is_nqchar, is_vschar};

/// The longest URL, client id or parameter value accepted, in bytes.
const MAX_VALUE: usize = 2048;

/// The most scopes or extra parameters accepted.
const MAX_ITEMS: usize = 64;

/// Parameters the flow sets itself, which an extra parameter cannot replace.
const RESERVED: [&str; 7] = ["response_type", "client_id", "redirect_uri", "scope", "state", "code_challenge", "code_challenge_method"];

/// A provider's authorization and token endpoints, client id, scopes, and any extra parameters
/// its authorization request needs. Both endpoints must be `https` URLs without a fragment.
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
    /// name and value without control characters.
    pub fn new(authorize_url: &str, token_url: &str, client_id: &str, scopes: &[&str], extra: &[(&str, &str)]) -> Result<Self, Error> {
        check_url(authorize_url, Field::AuthorizeUrl)?;
        let query = authorize_url.split_once('?').map_or("", |(_, query)| query);
        let present: Vec<String> = form_urlencoded::parse(query.as_bytes()).map(|(name, _)| name.into_owned()).collect();
        if present.iter().any(|name| RESERVED.contains(&name.as_str())) {
            return Err(Error::Invalid(Field::AuthorizeUrl));
        }
        check_url(token_url, Field::TokenUrl)?;
        if !all_in(client_id, MAX_VALUE, is_vschar) {
            return Err(Error::Invalid(Field::ClientId));
        }
        if scopes.len() > MAX_ITEMS || !scopes.iter().all(|scope| all_in(scope, MAX_VALUE, is_nqchar)) {
            return Err(Error::Invalid(Field::Scope));
        }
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

/// An `https` URL with a usable host and optional port, no fragment, no user information, and
/// only printable ASCII.
pub(crate) fn check_url(url: &str, field: Field) -> Result<(), Error> {
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(Error::Invalid(field));
    };
    let authority = rest.split(['/', '?']).next().unwrap_or_default();
    let usable = all_in(url, MAX_VALUE, |byte| byte > 0x20 && byte < 0x7f) && !url.contains('#') && split_authority(authority).is_some();
    if usable { Ok(()) } else { Err(Error::Invalid(field)) }
}

/// The host and port of an authority that is a DNS name, an IPv4 address or a bracketed IPv6
/// address, with an optional nonzero decimal port. An IPv6 host is returned without its brackets.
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
        (host, port)
    };
    let port = match port {
        None => None,
        Some(port) if !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) => Some(port.parse::<u16>().ok().filter(|port| *port != 0)?),
        Some(_) => return None,
    };
    Some((host, port))
}
