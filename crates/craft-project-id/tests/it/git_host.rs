//! A model of the host and port Git connects to for a remote URL, for checking `normalize_remote`.
//!
//! The model follows what git 2.43.0 on Linux and git 2.55.0 on Windows did when they were run on the
//! URLs in `observations.rs` and on others like them, the documented forms
//! (<https://git-scm.com/docs/git-clone#_git_urls>) and RFC 3986. It reads a URL the way each
//! transport does, with everything a transport tolerates, where `normalize_remote` accepts only what
//! every transport reads alike. The fuzz target includes this file.

use std::net::{Ipv4Addr, Ipv6Addr};

use craft_project_id::normalize_remote;

/// How the transports differ.
#[derive(Clone, Copy, PartialEq)]
enum Transport {
    Http,
    Ssh,
    Git,
}

const SCHEMES: [(&str, Transport, u16); 6] = [
    ("https://", Transport::Http, 443),
    ("http://", Transport::Http, 80),
    ("ssh://", Transport::Ssh, 22),
    ("git+ssh://", Transport::Ssh, 22),
    ("ssh+git://", Transport::Ssh, 22),
    ("git://", Transport::Git, 9418),
];

/// A URL that normalizes gives the host and port Git connects to, and has a path.
pub fn check(text: &str) {
    if let Ok(url) = normalize_remote(text) {
        let port = url.port().unwrap_or(default_port(text));
        assert_eq!(connects_to(text), Some((url.host().to_owned(), port)), "{text:?}");
        assert!(!url.host().is_empty() && !url.host().contains('@') && !url.path().is_empty(), "{text:?}");
    }
}

/// The port of the URL's form.
pub fn default_port(text: &str) -> u16 {
    SCHEMES.iter().find(|(prefix, ..)| text.starts_with(prefix)).map_or(22, |&(_, _, port)| port)
}

/// The host, in lowercase and without a trailing dot, and the port Git connects to. `None` when Git
/// or its transport refuses the URL, reads it as a local path or a remote helper, looks up a text that
/// is no host, or when two versions or platforms do different things.
pub fn connects_to(text: &str) -> Option<(String, u16)> {
    // No transport accepts every control character or space, raw or decoded.
    if text.chars().any(|c| c.is_control() || c == ' ') {
        return None;
    }
    let default = default_port(text);
    match SCHEMES.iter().find_map(|&(prefix, transport, _)| Some((transport, text.strip_prefix(prefix)?))) {
        Some((Transport::Http, rest)) => http(rest, default),
        Some((transport, rest)) => ssh_or_git(&decoded(rest), transport, default),
        None => scp(text),
    }
}

/// HTTP and HTTPS end the authority at `/`, `?` or `#` and decode the host after splitting the URL.
fn http(rest: &str, default: u16) -> Option<(String, u16)> {
    // An escaped control character is refused anywhere, `%00` included.
    if decoded(rest).contains(|c: char| c.is_ascii_control()) || rest.contains("%00") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_and_port = match authority.split('@').collect::<Vec<_>>()[..] {
        [host] | [_, host] => host,
        _ => return None,
    };
    let after_brackets = host_and_port.rfind(']').map_or(0, |i| i + 1);
    let (host, port) = match host_and_port[after_brackets..].find(':') {
        Some(i) => (&host_and_port[..after_brackets + i], &host_and_port[after_brackets + i + 1..]),
        None => (host_and_port, ""),
    };
    let port = match port {
        "" => default,
        digits if digits.chars().all(|c| c.is_ascii_digit()) => digits.parse().ok()?,
        _ => return None,
    };
    let host = match host.strip_prefix('[') {
        Some(address) => ipv6(address.strip_suffix(']')?)?,
        None => name(&decoded(host))?,
    };
    Some((host, port))
}

/// The `ssh` and `git` schemes read a text that is already decoded.
fn ssh_or_git(text: &str, transport: Transport, default: u16) -> Option<(String, u16)> {
    // A decoded space is accepted in the path.
    if text.chars().any(char::is_control) {
        return None;
    }
    let (user, host, port) = match bracketed(text)? {
        Some((user, inside, after)) => {
            // Only a `/` ends the authority.
            let (between, _) = after.split_once('/').filter(|(between, _)| !between.contains(' '))?;
            // The text between the `]` and the `:` is dropped, and so is a port that is no number.
            (user, inside, between.split_once(':').and_then(|(_, digits)| port_number(digits)))
        }
        None => {
            let (authority, _) = text.split_once('/')?;
            let (user, host_and_port) = match authority.rsplit_once('@') {
                Some((user, host_and_port)) => (Some(user), host_and_port),
                None => (None, authority),
            };
            // An empty port is the default. With a `:` in the user name, it stays in the host name.
            let host = host_and_port.strip_suffix(':').filter(|_| !user.is_some_and(|user| user.contains(':')));
            (user, host.unwrap_or(host_and_port), None)
        }
    };
    let (host, inner) = destination(user, host)?;
    // The `git` scheme looks up a user name, and a port in brackets, as a part of the name.
    let in_brackets = text.strip_prefix('[').and_then(|text| text.split(']').next()).unwrap_or_default();
    if transport == Transport::Git && (user.is_some() || in_brackets.contains('@') || (!in_brackets.is_empty() && inner.is_some())) {
        return None;
    }
    let port = port.or(inner).unwrap_or(default);
    // The SSH client refuses port 0.
    (transport == Transport::Git || port != 0).then_some((host, port))
}

/// The `scp` form decodes nothing.
fn scp(text: &str) -> Option<(String, u16)> {
    let before = text.split_once(':')?.0;
    // A `/` makes it a local path, and one character that opens no bracket is a drive on Windows.
    if before.contains('/') || (before.chars().count() == 1 && before != "[") || text.contains("://") {
        return None;
    }
    let (user, host_and_port, after) = match bracketed(text)? {
        Some((user, inside, after)) => (user, inside, after.split_once(':')?.1),
        None => {
            let path = &text[before.len() + 1..];
            match before.rsplit_once('@') {
                Some((user, host)) => (Some(user), host, path),
                // `name::rest` asks for a remote helper.
                None if path.starts_with(':') => return None,
                None => (None, before, path),
            }
        }
    };
    if after.is_empty() || after.starts_with('-') {
        return None;
    }
    let (host, port) = destination(user, host_and_port)?;
    // The SSH client refuses port 0.
    Some((host, port.unwrap_or(22))).filter(|&(_, port)| port != 0)
}

/// The text before the `@`, between the brackets and after them.
type Bracketed<'a> = (Option<&'a str>, &'a str, &'a str);

/// The bracketed text Git takes as the host: the one after the first `@[` that a `]` follows, wherever
/// it stands, or else the one the text starts with. The inner `None` means there is none, and the
/// outer one that an `@[` is not closed, which the model leaves open.
fn bracketed(text: &str) -> Option<Option<Bracketed<'_>>> {
    let (user, start) = match text.find("@[") {
        Some(at) => (Some(&text[..at]), at + 1),
        None if text.starts_with('[') => (None, 0),
        None => return Some(None),
    };
    let (inside, after) = text[start + 1..].split_once(']')?;
    Some(Some((user, inside, after)))
}

/// The host and port of an SSH destination. SSH takes the host after the last `@`, and Git refuses a
/// destination that starts with `-`.
fn destination(user: Option<&str>, host_and_port: &str) -> Option<(String, Option<u16>)> {
    let whole = user.map_or(host_and_port.to_owned(), |user| format!("{user}@{host_and_port}"));
    // SSH versions differ in the characters they refuse in a user name.
    if whole.starts_with(['-', '@']) || whole.contains([' ', '\\', ';', '\'', '$', '"', '`', '&', '<', '>', '|', '(', ')', '{', '}']) {
        return None;
    }
    let (user, host_and_port) = whole.rsplit_once('@').unwrap_or(("", &whole));
    if let Some(address) = ipv6(host_and_port) {
        return Some((address, None));
    }
    let (host, port) = match host_and_port.split_once(':') {
        None => (host_and_port, None),
        // With a `:` in the user name, the port stays in the host name. So does a text that is no number.
        Some(_) if user.contains(':') => return None,
        Some((host, digits)) => (host, Some(port_number(digits)?)),
    };
    Some((name(host).filter(|host| !host.starts_with('-'))?, port))
}

/// A port as the `ssh` and `git` schemes read it: a number up to 65535 that may have a `+`.
fn port_number(digits: &str) -> Option<u16> {
    digits.parse().ok()
}

fn ipv6(text: &str) -> Option<String> {
    text.parse::<Ipv6Addr>().ok().map(|address| format!("[{address}]"))
}

/// A name that every transport looks up as it is, in lowercase and without its last dot.
fn name(text: &str) -> Option<String> {
    let host = text.strip_suffix('.').unwrap_or(text).to_ascii_lowercase();
    let is_name = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "-._".contains(c);
    if host.is_empty() || host.ends_with('.') || !host.chars().all(is_name) {
        return None;
    }
    // A number at the end makes it an address, which HTTP clients rewrite unless it has four plain parts.
    let last = host.rsplit('.').next()?;
    let is_hex = last.starts_with("0x") && last[2..].chars().all(|c| c.is_ascii_hexdigit());
    let is_number = is_hex || last.chars().all(|c| c.is_ascii_digit());
    if is_number && (host.len() != text.len() || host.parse::<Ipv4Addr>().is_err()) {
        return None;
    }
    Some(host)
}

/// The text with its valid `%XX` escapes decoded once. Broken escapes and `%00` stay as they are.
fn decoded(text: &str) -> String {
    let mut pieces = text.split('%');
    let mut out = pieces.next().unwrap_or_default().as_bytes().to_vec();
    for piece in pieces {
        let escape = piece.get(..2).filter(|hex| hex.chars().all(|c| c.is_ascii_hexdigit()));
        match escape.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
            Some(byte) if byte != 0 => {
                out.push(byte);
                out.extend_from_slice(&piece.as_bytes()[2..]);
            }
            _ => {
                out.push(b'%');
                out.extend_from_slice(piece.as_bytes());
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
