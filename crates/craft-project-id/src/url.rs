//! Remote URL normalization.

use std::borrow::Cow;
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

/// The longest remote URL [`normalize_remote`] reads, in bytes.
pub const MAX_URL_BYTES: usize = 4096;

/// A remote URL reduced to the parts that name the repository: the host in lowercase, a port
/// other than the scheme's default, and the path without a trailing `.git`.
///
/// The scheme, the user name and any password are not kept, so `https://host/a/b.git` and
/// `git@host:a/b` give the same value. The one exception is a path in the home folder of the user who
/// logs in with SSH: `alice@host:~/repo` and `ssh://alice@host/~/repo` give the path `~alice/repo`,
/// and `host:~/repo` gives `~/repo`. Its `Display` form is `host[:port]/path`, which is a key for
/// comparing remotes and not a URL to fetch from.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RemoteUrl {
    host: String,
    port: Option<u16>,
    path: String,
}

impl RemoteUrl {
    /// The host in lowercase, with an IPv6 address in brackets.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The port, when the URL names one other than its scheme's default.
    pub fn port(&self) -> Option<u16> {
        self.port
    }

    /// The path, without a leading `/`, a trailing `/` or a trailing `.git`.
    /// A literal `%` is written as `%25`, and an escaped HTTP `/` is written as `%2F`.
    pub fn path(&self) -> &str {
        &self.path
    }
}

impl fmt::Display for RemoteUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.host)?;
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        write!(f, "/{}", self.path)
    }
}

/// Why [`normalize_remote`] did not accept a remote URL.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum UrlError {
    /// The URL is empty or holds only white space.
    Empty,
    /// The URL is longer than [`MAX_URL_BYTES`].
    TooLong,
    /// The URL holds a control character or white space, at its start and end included.
    Control,
    /// The URL is a path on this machine (`/srv/repo.git`, `../repo`, `C:\repo`, `file://`),
    /// which does not name the repository on another machine.
    LocalPath,
    /// The scheme is not `https`, `http`, `ssh`, `git+ssh`, `ssh+git` or `git`, in lowercase.
    UnsupportedScheme(String),
    /// The URL names no host.
    MissingHost,
    /// The host is not a valid host name, IPv4 address or bracketed IPv6 address.
    Host,
    /// The user name or password is empty, starts with `-`, or holds a character that is not accepted
    /// there. A password in an SSH URL and a user name in a `git://` URL are not accepted. Neither is an
    /// `@` in the path of the `scp` form (`user:password@host:path`), or in the path of a URL with a
    /// `:` after its host name and no user name (`https://user:12/34@host/path`).
    User,
    /// The port is not a decimal number from 1 to 65535.
    Port,
    /// The URL names no repository path.
    MissingPath,
    /// The path holds `@[`, which can make Git connect to the host after it (`ssh` and `git` URLs and
    /// the `scp` form), has more than one `/` before a leading `~` (`ssh` and `git` URLs), or, in the
    /// `scp` form, starts with `-` or `:`, holds `\` or `://`, or has a `~` after a first character
    /// that is ASCII and not `/`.
    Path,
    /// The path holds a `.` or `..` segment.
    DotSegment,
    /// The URL has a query or a fragment.
    QueryOrFragment,
    /// The path's `%XX` escapes decode to bytes that are not UTF-8.
    Encoding,
}

impl fmt::Display for UrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the remote URL is empty"),
            Self::TooLong => write!(f, "the remote URL is longer than {MAX_URL_BYTES} bytes"),
            Self::Control => f.write_str("the remote URL holds a control character or white space"),
            Self::LocalPath => f.write_str("the remote URL is a path on this machine"),
            Self::UnsupportedScheme(scheme) => write!(f, "the remote URL scheme `{scheme}` is not supported"),
            Self::MissingHost => f.write_str("the remote URL names no host"),
            Self::Host => f.write_str("the remote URL's host is not a valid host name or address"),
            Self::User => f.write_str("the remote URL's user name or password is not accepted"),
            Self::Port => f.write_str("the remote URL's port is not a number from 1 to 65535"),
            Self::MissingPath => f.write_str("the remote URL names no repository path"),
            Self::Path => f.write_str("the remote URL's path holds text that Git refuses or reads as another host or path"),
            Self::DotSegment => f.write_str("the remote URL's path holds a `.` or `..` segment"),
            Self::QueryOrFragment => f.write_str("the remote URL has a query or a fragment"),
            Self::Encoding => f.write_str("the remote URL's path does not decode to UTF-8 text"),
        }
    }
}

impl std::error::Error for UrlError {}

/// Normalizes the value of a remote's `url` setting. The text is read as given, so remove the line
/// end that `git remote get-url` prints after it.
///
/// The [forms](https://git-scm.com/docs/git-clone#_git_urls) `scheme://[user@]host[:port]/path` and
/// `[user@]host:path` (the `scp` form) are read, with an IPv6 address in brackets. HTTP and HTTPS
/// URLs may hold a password after the user name, `git://` URLs may not hold a user name, and the
/// `scp` form gives a port as `[host:port]:path`.
///
/// A URL is refused when Git versions or platforms connect to different hosts for it, or when Git
/// connects to another host than [RFC 3986](https://www.rfc-editor.org/rfc/rfc3986#section-3.2) names.
/// Settings such as `url.<base>.insteadOf` and `HostName` in the SSH configuration can still change
/// the host Git connects to.
///
/// In the `scp` form `host:team/app` and `host:/team/app` give the same path, as hosting services
/// serve both forms from one repository. On other servers the first one is in the home folder of the
/// user who logs in, so `alice@host:app` and `bob@host:app` give one value for two folders.
///
/// ```
/// use craft_project_id::normalize_remote;
///
/// let https = normalize_remote("https://Example.com/team/app.git").unwrap();
/// let scp = normalize_remote("git@example.com:team/app").unwrap();
/// assert_eq!(https, scp);
/// ```
pub fn normalize_remote(text: &str) -> Result<RemoteUrl, UrlError> {
    if text.trim().is_empty() {
        return Err(UrlError::Empty);
    }
    if text.len() > MAX_URL_BYTES {
        return Err(UrlError::TooLong);
    }
    if text.chars().any(char::is_control) {
        return Err(UrlError::Control);
    }
    let url = text.split_once("://").filter(|(scheme, _)| is_scheme(scheme));
    // A path on this machine may hold a space.
    if url.map_or_else(|| is_local_path(text), |(scheme, _)| scheme == "file") {
        return Err(UrlError::LocalPath);
    }
    if text.contains(char::is_whitespace) {
        return Err(UrlError::Control);
    }
    match url {
        Some((scheme, rest)) => with_scheme(scheme, rest),
        None => scp_form(text),
    }
}

/// A URL scheme: a letter, then letters, digits, `+`, `-` and `.`. One letter is a Windows drive.
fn is_scheme(s: &str) -> bool {
    let mut chars = s.chars();
    s.len() > 1 && chars.next().is_some_and(|c| c.is_ascii_alphabetic()) && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// Whether a remote without a scheme is a path on this machine: it has no `:`, or a `/` before the
/// first one, or one character before it, which is a drive on Windows and a host elsewhere.
fn is_local_path(text: &str) -> bool {
    text.split_once(':').is_none_or(|(before, _)| {
        // `[::1]:path` starts with an address.
        before.contains('/') || (!matches!(before, "" | "[") && before.chars().nth(1).is_none())
    })
}

/// `rest` is everything after `scheme://`.
fn with_scheme(scheme: &str, rest: &str) -> Result<RemoteUrl, UrlError> {
    match scheme {
        "https" | "http" | "ssh" | "git+ssh" | "ssh+git" | "git" => {}
        other => return Err(UrlError::UnsupportedScheme(other.to_owned())),
    }
    if rest.contains(['?', '#']) {
        return Err(UrlError::QueryOrFragment);
    }
    let Parts { host, port, user, path } = url_parts(scheme, rest)?;
    let http = matches!(scheme, "http" | "https");
    let decoded = percent_decode(path, http)?;
    // Git sends `//~/repo` as it is, and `/~/repo` as the home folder path `~/repo`.
    if !http && decoded.starts_with('/') && decoded.trim_start_matches('/').starts_with('~') {
        return Err(UrlError::Path);
    }
    let path = repository_path(&decoded)?;
    let login = user.filter(|_| !http).map(decoded_name);
    Ok(RemoteUrl { host, port, path: home_of(login.as_deref(), path) })
}

/// The parts of a remote URL, from [`url_parts`] and [`scp_parts`].
struct Parts<'a> {
    /// The host as [`RemoteUrl::host`] gives it.
    host: String,
    /// The port as [`RemoteUrl::port`] gives it.
    port: Option<u16>,
    /// The checked user name as written.
    user: Option<&'a str>,
    /// The path as written.
    path: &'a str,
}

/// `path` with the user name after a first segment `~`, the home folder of the user who logs in.
fn home_of(login: Option<&str>, path: String) -> String {
    match (login, path.strip_prefix('~')) {
        (Some(login), Some(below)) if below.is_empty() || below.starts_with('/') => format!("~{login}{below}"),
        _ => path,
    }
}

/// Takes a supported scheme and the text after `scheme://`, without `?` and `#`.
fn url_parts<'a>(scheme: &str, rest: &'a str) -> Result<Parts<'a>, UrlError> {
    let (authority, path) = rest.split_once('/').ok_or(UrlError::MissingPath)?;
    let (user, host) = match authority.rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, authority),
    };
    let http = matches!(scheme, "http" | "https");
    let user_is_read = match user {
        None => true,
        Some(user) if http => is_http_userinfo(user),
        Some(user) => scheme != "git" && is_ssh_user(unescaped(user)),
    };
    if !user_is_read {
        return Err(UrlError::User);
    }
    let (host, port) = match host.strip_prefix('[') {
        Some(bracketed) => {
            let (inside, after) = bracketed.split_once(']').ok_or(UrlError::Host)?;
            let digits = if after.is_empty() { after } else { after.strip_prefix(':').ok_or(UrlError::Host)? };
            (ipv6_host(inside)?, port_number(digits)?)
        }
        None => {
            let (name, digits) = host.split_once(':').unwrap_or((host, ""));
            let parts = (host_name(&decoded_name(name))?, port_number(digits)?);
            // In `alice:12/34@host/path` Git connects to the host `alice`, and the rest of the
            // password is in the path.
            if user.is_none() && host.contains(':') && path.contains('@') {
                return Err(UrlError::User);
            }
            parts
        }
    };
    // Outside HTTP, Git takes a bracketed text after an `@` as the host, in the path as well.
    if !http && unescaped(path).zip(unescaped(path).skip(1)).any(|pair| pair == (b'@', b'[')) {
        return Err(UrlError::Path);
    }
    let default = match scheme {
        "https" => 443,
        "http" => 80,
        "git" => 9418,
        _ => 22,
    };
    Ok(Parts { host, port: port.filter(|&port| port != default), user, path })
}

/// Decodes a URL path's valid `%XX` escapes. HTTP paths keep escaped `/` as `%2F`; SSH and Git
/// paths decode every escape. A literal `%`, including one that starts no valid escape, is
/// written as `%25`. The `scp` form is not decoded.
fn percent_decode(path: &str, preserve_slashes: bool) -> Result<String, UrlError> {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        match escape_at(bytes, i) {
            Some(decoded) => {
                match decoded {
                    b'/' if preserve_slashes => out.extend_from_slice(b"%2F"),
                    b'%' => out.extend_from_slice(b"%25"),
                    _ => out.push(decoded),
                }
                i += 3;
            }
            None => {
                if b == b'%' {
                    out.extend_from_slice(b"%25");
                } else {
                    out.push(b);
                }
                i += 1;
            }
        }
    }
    let decoded = String::from_utf8(out).map_err(|_| UrlError::Encoding)?;
    if decoded.chars().any(|c| c.is_control()) {
        return Err(UrlError::Control);
    }
    Ok(decoded)
}

/// The byte a valid `%XX` escape at `bytes[i]` stands for, or `None` when no valid escape starts there.
fn escape_at(bytes: &[u8], i: usize) -> Option<u8> {
    if *bytes.get(i)? != b'%' {
        return None;
    }
    Some((hex_digit(*bytes.get(i + 1)?)? << 4) | hex_digit(*bytes.get(i + 2)?)?)
}

fn hex_digit(b: u8) -> Option<u8> {
    char::from(b).to_digit(16).map(|d| d as u8)
}

/// The `[user@]host:path` form.
fn scp_form(text: &str) -> Result<RemoteUrl, UrlError> {
    let Parts { host, port, user, path } = scp_parts(text)?;
    if path.contains(['?', '#']) {
        return Err(UrlError::QueryOrFragment);
    }
    let path = repository_path(&path.replace('%', "%25"))?;
    Ok(RemoteUrl { host, port, path: home_of(user, path) })
}

/// Takes a remote without a `scheme://` that is no path on this machine.
fn scp_parts(text: &str) -> Result<Parts<'_>, UrlError> {
    let (before, _) = text.split_once(':').ok_or(UrlError::LocalPath)?;
    let (user, rest) = match before.split_once('@') {
        Some((user, _)) if !text.starts_with('[') => (Some(user), text.get(user.len() + 1..).unwrap_or_default()),
        _ => (None, text),
    };
    let (user, host, port, path) = match rest.strip_prefix('[') {
        Some(bracketed) => {
            let (inside, after) = bracketed.split_once(']').ok_or(UrlError::Host)?;
            let path = after.strip_prefix(':').ok_or(UrlError::Host)?;
            let (user, name) = match inside.split_once('@') {
                Some((inner, name)) if user.is_none() => (Some(inner), name),
                _ => (user, inside),
            };
            match name.split_once(':') {
                Some((name, digits)) if !digits.contains(':') => {
                    if digits.is_empty() {
                        return Err(UrlError::Port);
                    }
                    (user, host_name(name)?, port_number(digits)?, path)
                }
                Some(_) => (user, ipv6_host(name)?, None, path),
                None => (user, host_name(name)?, None, path),
            }
        }
        None => {
            let (name, path) = rest.split_once(':').ok_or(UrlError::Host)?;
            (user, host_name(name)?, None, path)
        }
    };
    if user.is_some_and(|user| !is_ssh_user(user.bytes())) {
        return Err(UrlError::User);
    }
    if path.starts_with([':', '-']) || path.contains('\\') || path.contains("@[") || text.contains("://") {
        return Err(UrlError::Path);
    }
    // Git drops one byte before a `~`: it sends `host:a~b/repo` as the home folder path `~b/repo`.
    if !path.starts_with('/') && path.as_bytes().get(1) == Some(&b'~') {
        return Err(UrlError::Path);
    }
    // In `user:password@host:path` Git connects to the host `user`, and in
    // `user@mail.example:password@host:path` to `mail.example`. The password is in the path.
    if path.contains('@') {
        return Err(UrlError::User);
    }
    Ok(Parts { host, port: port.filter(|&port| port != 22), user, path })
}

/// The bytes of `text` with each valid `%XX` escape decoded once. A `%` that starts no valid escape
/// is given as it is.
fn unescaped(text: &str) -> impl Iterator<Item = u8> + '_ {
    let bytes = text.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        let escape = escape_at(bytes, i);
        let byte = escape.or_else(|| bytes.get(i).copied())?;
        i += if escape.is_some() { 3 } else { 1 };
        Some(byte)
    })
}

/// A user name for SSH: ASCII letters, digits and `_`, and after the first character also `.`, `~`,
/// `+` and `-`.
fn is_ssh_user(mut user: impl Iterator<Item = u8>) -> bool {
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    user.next().is_some_and(word) && user.all(|b| word(b) || matches!(b, b'.' | b'~' | b'+' | b'-'))
}

/// The user name and password of an HTTP URL: the `userinfo` characters of
/// [RFC 3986](https://www.rfc-editor.org/rfc/rfc3986#section-3.2.1), with no escape that stands for a
/// control character and no `-` at the start.
fn is_http_userinfo(text: &str) -> bool {
    let bytes = text.as_bytes();
    unescaped(text).next().is_some_and(|b| b != b'-')
        && bytes.iter().enumerate().all(|(i, b)| match b {
            b'%' => escape_at(bytes, i).is_some_and(|decoded| !decoded.is_ascii_control()),
            _ => b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:".contains(b),
        })
}

/// A host or user name with its escapes decoded. A `%` that starts no valid escape and a byte outside
/// ASCII stay characters that [`host_name`] refuses.
fn decoded_name(text: &str) -> Cow<'_, str> {
    if text.contains('%') { Cow::Owned(unescaped(text).map(char::from).collect()) } else { Cow::Borrowed(text) }
}

/// A host name or an IPv4 address in lowercase, without the dot that may end a full name. A last
/// label that is a number makes the host an address, which must be four decimal numbers.
fn host_name(text: &str) -> Result<String, UrlError> {
    if text.is_empty() {
        return Err(UrlError::MissingHost);
    }
    let name = text.strip_suffix('.').unwrap_or(text);
    let is_label = |label: &str| {
        (1..=63).contains(&label.len()) && !label.starts_with('-') && label.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    };
    if name.len() > 253 || !name.split('.').all(is_label) {
        return Err(UrlError::Host);
    }
    let ends_with_dot = name.len() != text.len();
    let last = name.rsplit('.').next().unwrap_or(name);
    let is_number = match last.strip_prefix("0x").or_else(|| last.strip_prefix("0X")) {
        Some(digits) => digits.bytes().all(|b| b.is_ascii_hexdigit()),
        None => last.bytes().all(|b| b.is_ascii_digit()),
    };
    if is_number && (ends_with_dot || name.parse::<Ipv4Addr>().is_err()) {
        return Err(UrlError::Host);
    }
    // A name of one label can go through a DNS search list, and the same name with a dot does not.
    if ends_with_dot && !name.contains('.') {
        return Err(UrlError::Host);
    }
    Ok(name.to_ascii_lowercase())
}

/// The IPv6 address between brackets, in brackets and in its canonical form.
fn ipv6_host(inside: &str) -> Result<String, UrlError> {
    inside.parse::<Ipv6Addr>().map(|address| format!("[{address}]")).map_err(|_| UrlError::Host)
}

/// The text after the `:` of a port: decimal digits for 1 to 65535, or nothing.
fn port_number(digits: &str) -> Result<Option<u16>, UrlError> {
    if digits.is_empty() {
        return Ok(None);
    }
    // The parser alone would also read a leading `+`.
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(UrlError::Port);
    }
    digits.parse().ok().filter(|&port| port != 0).map(Some).ok_or(UrlError::Port)
}

/// The repository path: segments joined by `/`, with no empty, `.` or `..` segment and no
/// trailing `.git`. A path of one segment that starts with `~` keeps it, since `~app.git` is the home
/// folder of the user `app.git`.
fn repository_path(raw: &str) -> Result<String, UrlError> {
    let mut segments: Vec<&str> = Vec::new();
    for segment in raw.split('/') {
        match segment {
            "" => {}
            "." | ".." => return Err(UrlError::DotSegment),
            s => segments.push(s),
        }
    }
    let home = segments.len() == 1 && segments.first().is_some_and(|name| name.starts_with('~'));
    if let Some(last) = segments.last_mut().filter(|_| !home) {
        if *last == ".git" {
            segments.pop();
        } else if let Some(stem) = last.strip_suffix(".git")
            && !stem.is_empty()
        {
            *last = stem;
        }
    }
    if segments.is_empty() {
        return Err(UrlError::MissingPath);
    }
    Ok(segments.join("/"))
}
