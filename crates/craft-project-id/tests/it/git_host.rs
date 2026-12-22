//! The host Git connects to for an SSH URL, a Git URL or the `scp` form, worked out separately from
//! the crate, to check the crate's answer against. The fuzz target `remote_url` uses this file too.
//!
//! It follows `parse_connect_url` and `host_end` in
//! https://github.com/git/git/blob/master/connect.c: decode the whole URL, look for brackets at the
//! first `@[` in all of it or, when there is none, at its start, and end the host at the first `/`
//! (the first `:` in the `scp` form) after them. Then look for brackets in that part alone and take
//! the host from them. The SSH client reads the host after the last `@`. A Git URL has no user name:
//! Git looks up `user@host` as a whole, which names no host, so the user is dropped here too.

use std::net::Ipv6Addr;

/// The host in the form `RemoteUrl::host` writes it, or `None` for HTTP, HTTPS and local paths.
pub fn git_host(url: &str) -> Option<String> {
    let url = url.trim();
    let (text, separator) = match url.split_once("://") {
        Some((scheme, rest)) => match scheme.to_ascii_lowercase().as_str() {
            "ssh" | "git+ssh" | "ssh+git" | "git" => (decoded(rest), '/'),
            _ => return None,
        },
        None => {
            let colon = url.find(':')?;
            if url.find('/').is_some_and(|slash| slash < colon) {
                return None;
            }
            (url.to_owned(), ':')
        }
    };
    let search_from = brackets(&text).map_or(0, |(_, close)| close);
    let end = search_from + text.get(search_from..)?.find(separator)?;
    let before_path = text.get(..end)?;
    // The text after the `]`, such as `:22`, is left out.
    let destination = match brackets(before_path) {
        Some((open, close)) => format!("{}{}", before_path.get(..open)?, before_path.get(open + 1..close)?),
        None => before_path.to_owned(),
    };
    let host = destination.rsplit('@').next()?;
    if let Ok(address) = host.parse::<Ipv6Addr>() {
        return Some(format!("[{address}]"));
    }
    let host = host.split(':').next()?;
    Some(host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase())
}

/// Where the `[` and the `]` are that Git reads as the host's brackets.
fn brackets(text: &str) -> Option<(usize, usize)> {
    let open = text.find("@[").map_or(0, |at| at + 1);
    let inner = text.get(open..)?.strip_prefix('[')?;
    Some((open, open + 1 + inner.find(']')?))
}

fn decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        let escape = (b == b'%').then(|| text.get(i + 1..i + 3)).flatten().filter(|hex| hex.bytes().all(|h| h.is_ascii_hexdigit()));
        match escape.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
            Some(value) => {
                out.push(value);
                i += 3;
            }
            None => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
