//! Remote URL normalization.

use std::fmt;
use std::net::Ipv6Addr;

/// The longest remote URL [`normalize_remote`] reads, in bytes.
pub const MAX_URL_BYTES: usize = 4096;

/// A remote URL reduced to the parts that name the repository: the host in lowercase, a port
/// other than the scheme's default, and the path without a trailing `.git`.
///
/// The scheme, the user name and any password are not kept, so `https://host/a/b.git` and
/// `git@host:a/b` give the same value. A path in the user's home folder on the server
/// (`host:~/repo` or `ssh://host/~/repo`) starts with `~`. Its `Display` form is
/// `host[:port]/path`, which is a key for comparing remotes and not a URL to fetch from.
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
    /// The URL is empty or only white space.
    Empty,
    /// The URL is longer than [`MAX_URL_BYTES`].
    TooLong,
    /// The URL holds a control character or white space inside it.
    Control,
    /// The URL is a path on this machine (`/srv/repo.git`, `../repo`, `C:\repo`, `file://`),
    /// which does not name the repository on another machine.
    LocalPath,
    /// The scheme is not `https`, `http`, `ssh`, `git+ssh`, `ssh+git` or `git`.
    UnsupportedScheme(String),
    /// The URL names no host.
    MissingHost,
    /// The host holds a character other than ASCII letters, digits, `-`, `.` and `_`, the text
    /// in brackets is not an IPv6 address, a `%XX` escape in the host (or in the port of an SSH or
    /// Git URL) decodes to a byte other than those, or one in the user name or password of an SSH or
    /// Git URL decodes to `/`, `@`, `:`, `[`, `]` or a control character. Also returned when the user
    /// name holds an `@`, when the user name of an SSH or Git URL or of the `scp` form holds a `[` or
    /// `]`, and when Git would read the host of such a URL from a later `@[`.
    Host,
    /// The port is not a number from 1 to 65535.
    Port,
    /// The URL names no repository path.
    MissingPath,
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
            Self::Port => f.write_str("the remote URL's port is not a number from 1 to 65535"),
            Self::MissingPath => f.write_str("the remote URL names no repository path"),
            Self::DotSegment => f.write_str("the remote URL's path holds a `.` or `..` segment"),
            Self::QueryOrFragment => f.write_str("the remote URL has a query or a fragment"),
            Self::Encoding => f.write_str("the remote URL's path does not decode to UTF-8 text"),
        }
    }
}

impl std::error::Error for UrlError {}

/// Normalizes a remote URL as Git reads it from a remote's `url` setting.
///
/// The forms `scheme://[user[:password]@]host[:port]/path` and `[user@]host:path` (the `scp`
/// form, which Git uses when a `:` comes before any `/`) are read. A single letter before the
/// `:` is read as a Windows drive, so `C:/repo` is a local path, while `git@x:repo` names the
/// host `x`.
///
/// In the `scp` form `host:team/app` and `host:/team/app` give the same path, as hosting services
/// serve both forms from one repository; a path that starts with `~` keeps it.
///
/// Git reads the host of an SSH URL, a Git URL and the `scp` form from the first `@[` that a `]`
/// follows, wherever it is in the URL. A URL whose host this function would read from another
/// place, or whose user name holds an `@`, returns [`UrlError::Host`].
///
/// ```
/// use craft_project_id::normalize_remote;
///
/// let https = normalize_remote("https://Example.com/team/app.git").unwrap();
/// let scp = normalize_remote("git@example.com:team/app").unwrap();
/// assert_eq!(https, scp);
/// ```
pub fn normalize_remote(text: &str) -> Result<RemoteUrl, UrlError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(UrlError::Empty);
    }
    if text.len() > MAX_URL_BYTES {
        return Err(UrlError::TooLong);
    }
    if text.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(UrlError::Control);
    }
    if let Some((scheme, rest)) = text.split_once("://")
        && is_scheme(scheme)
    {
        return with_scheme(&scheme.to_ascii_lowercase(), rest);
    }
    scp_form(text)
}

/// A URL scheme: a letter, then letters, digits, `+`, `-` and `.`.
fn is_scheme(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic()) && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// `rest` is everything after `scheme://`.
fn with_scheme(scheme: &str, rest: &str) -> Result<RemoteUrl, UrlError> {
    let default_port = match scheme {
        "https" => 443,
        "http" => 80,
        "ssh" | "git+ssh" | "ssh+git" => 22,
        "git" => 9418,
        "file" => return Err(UrlError::LocalPath),
        other => return Err(UrlError::UnsupportedScheme(other.to_owned())),
    };
    if rest.contains(['?', '#']) {
        return Err(UrlError::QueryOrFragment);
    }
    let (authority, path) = match rest.find('/') {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    let (user, host_port) = authority.rsplit_once('@').unwrap_or(("", authority));
    let is_http = matches!(scheme, "http" | "https");
    if is_http {
        // Git's HTTP client ends the user name at the first `@`.
        if user.contains('@') {
            return Err(UrlError::Host);
        }
    } else {
        check_user_delimiters(user)?;
        check_user_escapes(user)?;
    }
    // Most hosts hold no escape, and those are read without a decoded copy.
    let (host, port) = if !host_port.contains('%') {
        host_and_port(host_port)?
    } else if is_http {
        host_and_port(&decode_http_host(host_port)?)?
    } else {
        host_and_port(&decode_authority(host_port)?)?
    };
    let path = percent_decode(path, is_http)?;
    // `user@[address]` holds the first `@[`, so Git does not look for one in the path.
    let bracketed_after_user = host_port.starts_with('[') && host_port.len() < authority.len();
    if !is_http && !bracketed_after_user && bracketed_host(&path).is_some() {
        return Err(UrlError::Host);
    }
    let path = repository_path(&path)?;
    Ok(RemoteUrl { host, port: port.filter(|&p| p != default_port), path })
}

/// The text before the first `@[` and the text after it, when a `]` follows. Git reads the host of
/// an SSH URL, a Git URL and the `scp` form from there, wherever it is in the URL.
fn bracketed_host(text: &str) -> Option<(&str, &str)> {
    text.split_once("@[").filter(|(_, rest)| rest.contains(']'))
}

/// Checks that the user name and password of an SSH or Git URL, or of the `scp` form, hold no `@`,
/// `[` or `]`, which Git or its SSH client may read as the start or the end of the host.
fn check_user_delimiters(user: &str) -> Result<(), UrlError> {
    if user.contains(['@', '[', ']']) { Err(UrlError::Host) } else { Ok(()) }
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

/// Decodes the valid `%XX` escapes in the host of an HTTP or HTTPS URL, which the HTTP client
/// decodes after it has read the port. The port is not decoded, so an escape in it returns
/// [`UrlError::Port`]. The escapes follow the rule of [`decode_authority`]. An IPv6 host in
/// brackets is not decoded.
fn decode_http_host(host_port: &str) -> Result<String, UrlError> {
    if host_port.starts_with('[') {
        return Ok(host_port.to_owned());
    }
    match host_port.rsplit_once(':') {
        Some((host, port)) => Ok(format!("{}:{port}", decode_authority(host)?)),
        None => decode_authority(host_port),
    }
}

/// Decodes the valid `%XX` escapes in the `host[:port]` of an SSH or Git URL, as Git decodes the
/// whole of such a URL before it reads the host and port.
///
/// An escape may stand only for an ASCII letter, a digit, `-`, `.` or `_`. One that decodes to
/// any other byte, such as `/`, `@`, `:`, `[`, `%`, a NUL or another control character, returns
/// [`UrlError::Host`], so an escaped delimiter is never read as a delimiter.
fn decode_authority(authority: &str) -> Result<String, UrlError> {
    let bytes = authority.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        match escape_at(bytes, i) {
            Some(decoded) if decoded.is_ascii_alphanumeric() || matches!(decoded, b'-' | b'.' | b'_') => {
                out.push(decoded);
                i += 3;
            }
            Some(_) => return Err(UrlError::Host),
            None => {
                out.push(b);
                i += 1;
            }
        }
    }
    // Only ASCII bytes replace escapes, so text that was UTF-8 stays UTF-8.
    String::from_utf8(out).map_err(|_| UrlError::Host)
}

/// Checks the valid `%XX` escapes in the user name and password of an SSH or Git URL, which Git
/// decodes with the rest of the URL. An escape that decodes to `/`, `@`, `:`, `[`, `]` or a control
/// character returns [`UrlError::Host`]. The user name is not kept, so other escapes in it are
/// accepted.
fn check_user_escapes(user: &str) -> Result<(), UrlError> {
    let bytes = user.as_bytes();
    let refused = (0..bytes.len()).filter_map(|i| escape_at(bytes, i)).any(|b| b.is_ascii_control() || matches!(b, b'/' | b'@' | b':' | b'[' | b']'));
    if refused { Err(UrlError::Host) } else { Ok(()) }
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

/// `address` in brackets in its canonical text form, when it is an IPv6 address.
fn ipv6_host(address: &str) -> Option<String> {
    address.parse::<Ipv6Addr>().ok().map(|a| format!("[{a}]"))
}

/// The `[user@]host:path` form.
fn scp_form(text: &str) -> Result<RemoteUrl, UrlError> {
    let (before_colon, after_colon) = text.split_once(':').ok_or(UrlError::LocalPath)?;
    if before_colon.contains('/') {
        return Err(UrlError::LocalPath);
    }
    // A Windows drive such as `C:\repo` or `C:/repo`.
    if before_colon.len() == 1 && before_colon.chars().all(|c| c.is_ascii_alphabetic()) {
        return Err(UrlError::LocalPath);
    }
    let bracketed = match bracketed_host(text) {
        // `user@[host]:path`: the user comes off before the brackets are read.
        Some((user, rest)) => {
            check_user_delimiters(user)?;
            // This `@[` is in the path, after the `:` that ends the host.
            if user.contains(':') {
                return Err(UrlError::Host);
            }
            Some((Some(user), rest))
        }
        // When an `@[` with no `]` follows, Git does not read the brackets at the start, and ends the
        // host at the first `:` even inside them.
        None if text.starts_with('[') && text.contains("@[") && !before_colon.contains(']') => return Err(UrlError::Host),
        None => text.strip_prefix('[').map(|rest| (None, rest)),
    };
    let (host_part, path) = if let Some((outer_user, inner)) = bracketed {
        // `[host]:path`, with an IPv6 address or a `host:port` in the brackets.
        let (inside, after) = inner.split_once(']').ok_or(UrlError::Host)?;
        let path = after.strip_prefix(':').ok_or(UrlError::Host)?;
        // `[user@host]:path` holds the user in the brackets instead of before them.
        let inside = match inside.rsplit_once('@') {
            Some(_) if outer_user.is_some() => return Err(UrlError::Host),
            Some((user, host)) => {
                check_user_delimiters(user)?;
                host
            }
            None => inside,
        };
        if let Some(host) = ipv6_host(inside) {
            return finish_scp(host, None, path);
        }
        (inside, path)
    } else {
        let host_part = match before_colon.rsplit_once('@') {
            Some((user, host)) => {
                check_user_delimiters(user)?;
                host
            }
            None => before_colon,
        };
        (host_part, after_colon)
    };
    let (host, port) = host_and_port(host_part)?;
    finish_scp(host, port, path)
}

fn finish_scp(host: String, port: Option<u16>, path: &str) -> Result<RemoteUrl, UrlError> {
    if path.contains(['?', '#']) {
        return Err(UrlError::QueryOrFragment);
    }
    let path = repository_path(&path.replace('%', "%25"))?;
    Ok(RemoteUrl { host, port: port.filter(|&p| p != 22), path })
}

/// Splits `host[:port]` or `[ipv6][:port]`, lowercases the host and checks both.
fn host_and_port(s: &str) -> Result<(String, Option<u16>), UrlError> {
    let (host, port) = if let Some(inner) = s.strip_prefix('[') {
        let (address, after) = inner.split_once(']').ok_or(UrlError::Host)?;
        let host = ipv6_host(address).ok_or(UrlError::Host)?;
        let port = match after {
            "" => None,
            _ => Some(after.strip_prefix(':').ok_or(UrlError::Host)?),
        };
        (host, port)
    } else {
        let (host, port) = match s.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (s, None),
        };
        let host = host.strip_suffix('.').unwrap_or(host);
        if host.is_empty() {
            return Err(UrlError::MissingHost);
        }
        if !host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')) {
            return Err(UrlError::Host);
        }
        (host.to_ascii_lowercase(), port)
    };
    let port = match port {
        // `host:` with an empty port is the default port.
        None | Some("") => None,
        Some(p) => {
            if !p.chars().all(|c| c.is_ascii_digit()) {
                return Err(UrlError::Port);
            }
            match p.parse::<u16>() {
                Ok(0) | Err(_) => return Err(UrlError::Port),
                Ok(n) => Some(n),
            }
        }
    };
    Ok((host, port))
}

/// The repository path: segments joined by `/`, with no empty, `.` or `..` segment and no
/// trailing `.git`.
fn repository_path(raw: &str) -> Result<String, UrlError> {
    let mut segments: Vec<&str> = Vec::new();
    for segment in raw.split('/') {
        match segment {
            "" => {}
            "." | ".." => return Err(UrlError::DotSegment),
            s => segments.push(s),
        }
    }
    if let Some(last) = segments.last_mut() {
        if *last == ".git" {
            segments.pop();
        } else if let Some(stem) = last.strip_suffix(".git")
            && !stem.is_empty()
        {
            *last = stem;
        }
    }
    if segments.is_empty() || segments == ["~"] {
        return Err(UrlError::MissingPath);
    }
    Ok(segments.join("/"))
}
