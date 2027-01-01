//! `cargo xtask secrets`: no file that Git tracks or would add holds a token shape.
//!
//! The step reads the files that `git ls-files` lists as tracked and the untracked files that the
//! ignore rules do not exclude, as they are on disk, as `cargo xtask layers` lists a crate's files.
//! It reads no list of names. It leaves out the untracked files in Cargo's output folders, the
//! files of a submodule or nested repository (which that repository checks), and a tracked file
//! deleted on disk, and it reads a symbolic link as the path it holds, not the file it leads to. It
//! fails on:
//!
//! - A key or token with a fixed prefix at the start of a word ([`PREFIXED`]): access key ids
//!   (`AKIA`, `ASIA`, `ABIA` or `ACCA` and 16 uppercase letters and digits), API keys (`AIza`,
//!   `sk-ant-`, `sk-`, `gsk_` and `xai-`), access tokens (`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`,
//!   `github_pat_`, `glpat-`, `hf_`, `npm_` and `ya29.`), upload tokens (`pypi-AgE`), bot, user and
//!   app tokens (`xoxb-`, the other `xox` prefixes and `xapp-`), and secret keys (`sk_live_`,
//!   `sk_test_`, `rk_live_` and `rk_test_`). A word starts after a byte that is not a letter, a
//!   digit, `_` or `-`, after an escape such as `\n`, or after a percent-encoded byte such as `%3D`.
//! - A JSON Web Token: three base64url segments of at least 10 characters joined by dots, the
//!   first two starting with `eyJ`.
//! - A private-key header: a PEM `BEGIN` line whose label holds `PRIVATE KEY`.
//! - A password in a URL (`scheme://user:password@host`) that looks random, as an assigned value
//!   does below.
//! - A high-entropy value assigned to a name that holds one of [`SECRET_WORDS`] and whose last part
//!   is none of [`NOT_SECRET_ENDINGS`]: the name, then `=`, `:`, `:=`, `=>`, `?=`, `,` after a name
//!   in quotes, or `]` and `=` after a name in quotes, then a value of letters, digits, `+`, `/`,
//!   `=`, `_` and `-` (in quotes also `!#$%&*?@^~`) that looks random: at least 32 hexadecimal
//!   digits, with `-` between them as in a UUID, that hold a digit and a letter with a Shannon
//!   entropy of at least 3.0 bits per character; at least 20 characters that mix uppercase
//!   letters, lowercase letters and digits with an entropy of at least 3.5; or at least 32 digits
//!   and letters of one case, with both, and an entropy of at least 4.0. A type may stand between
//!   the name and the value (`NAME: &str = "..."`), `Bearer` or `Basic` before the value, and one
//!   of [`CONSTRUCTORS`] around a string literal (`Some(String::from("..."))`). A backslash may come
//!   before each quote, as in JSON inside a string literal. In Rust, TOML and JSON files the value is
//!   a string literal, unless the name starts a string. A value on a later line than the `=` or `:`
//!   before it is read only as a string literal. A value outside quotes is not reported when a
//!   backtick ends it and a `:` or a space comes before it, because it can be the name of a type, or
//!   when a backslash outside a string or two in a string end it, because it can be part of a path.
//!
//! A problem names the file, the line and the shape, never the value. It names a secret by its
//! name, or by the secret word the name holds when the name or a part of it is long, a part looks
//! random or the name holds a key or token. A file that holds a zero byte is also read as UTF-16 in
//! both byte orders, from its first and its second byte. The step reads each file whole, and a file
//! larger than [`MAX_FILE_BYTES`] is a problem, as are a tracked file a sparse checkout left off the
//! disk, a file reached through a folder link that leads out of the repository, and a path that is
//! neither a regular file nor a symbolic link. The step reports at most 1000 problems.
//!
//! It runs on the calling thread, reads one file at a time into a buffer it reuses, and looks at
//! each byte a fixed number of times.

use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use craft_xtask::runner::StepLog;

use crate::layers::{self, GitFile};
use crate::workspace;

/// The largest file the step reads. A larger one is a problem.
pub const MAX_FILE_BYTES: u64 = 64 << 20;

/// How many problems the step lists. It stops reading there, so the list stays small whatever the
/// files hold.
const MAX_PROBLEMS: usize = 1000;

/// The words a secret's name holds, matched in lowercase after `_`, `-` and `.` are removed from
/// the name. `passw` stands for password and passwd.
pub const SECRET_WORDS: &[&str] =
    &["secret", "token", "passw", "passphrase", "credential", "apikey", "accesskey", "accountkey", "privatekey", "authorization"];

/// Names whose last part is one of these, as `token_id`, `secretPath` and `token_sha256` are, are not
/// checked. A part starts after `_`, `-` or `.`, or at an uppercase letter after a lowercase one.
const NOT_SECRET_ENDINGS: &[&str] =
    &["id", "name", "path", "file", "url", "uri", "env", "var", "hash", "sha1", "sha256", "sha384", "sha512", "digest", "checksum", "fingerprint"];

/// The fewest characters of an assigned value that mixes uppercase letters, lowercase letters and
/// digits that the step reports.
const MIN_VALUE: usize = 20;

/// The fewest hexadecimal digits of an assigned value made of hexadecimal digits and `-` that the
/// step reports.
const MIN_HEX_VALUE: usize = 32;

/// The fewest characters of an assigned value made of digits and letters of one case that the step
/// reports.
const MIN_ONE_CASE_VALUE: usize = 32;

/// The lowest Shannon entropy, in bits per character, of a mixed-case assigned value that the step
/// reports.
const MIN_ENTROPY: f64 = 3.5;

/// The lowest Shannon entropy of the hexadecimal digits of an assigned value that the step reports.
const MIN_HEX_ENTROPY: f64 = 3.0;

/// The lowest Shannon entropy of an assigned value made of digits and letters of one case that the
/// step reports.
const MIN_ONE_CASE_ENTROPY: f64 = 4.0;

/// The bytes besides [`is_value_byte`]'s that an assigned value in quotes may hold.
const QUOTED_VALUE_EXTRA: &[u8] = b"!#$%&*?@^~";

/// The longest part of a name that a problem prints. A name with a longer part, or with a part
/// that looks random, is printed as the secret word it holds.
const MAX_PRINTED_PART: usize = 32;

/// How much of a name the step looks for a secret word in, after `_`, `-` and `.` are removed: of a
/// longer name, its last characters.
const MAX_NAME: usize = 64;

/// The longest type the step reads between a name and its value, as in `NAME: &str = "..."`.
const MAX_TYPE: usize = 64;

/// The longest constructor the step reads between a name and the string literal it holds, as in
/// `Some(String::from("..."))`, without the spaces and line breaks after its parentheses.
const MAX_CONSTRUCTOR: usize = 64;

/// The most spaces, tabs and line breaks the step skips after the parentheses of a constructor.
const MAX_CONSTRUCTOR_BLANKS: usize = 256;

/// The constructors that hold a value as it is. The string in another call, as in
/// `keyring.get("...")` or `PathBuf::from("...")`, can be the name of an entry or a path.
const CONSTRUCTORS: &[&str] =
    &["Some", "Ok", "String::from", "Secret::new", "SecretString::new", "SecretString::from", "HeaderValue::from_static", "HeaderValue::from_str"];

/// The bytes that end an assigned value outside quotes. A backslash ends one only in a string, where
/// it starts an escape, such as the `\r\n` after a header.
const BARE_VALUE_ENDS: &[u8] = b" \t\r\n;,#)}]&\"'`\\";

/// The extensions of the files in which an assigned value is a string literal.
const LITERAL_VALUE_EXTENSIONS: &[&str] = &["rs", "toml", "lock", "json"];

/// The start of a PEM header line.
const PEM_BEGIN: &[u8] = b"-----BEGIN ";

/// The dashes that end a PEM header's label.
const PEM_DASHES: &[u8] = b"-----";

/// The start of a JSON Web Token's header and payload: `{"` in base64url.
const JWT_START: &[u8] = b"eyJ";

/// The fewest characters in each segment of a JSON Web Token, after `eyJ`.
const JWT_SEGMENT: usize = 10;

/// A key or token that starts with a fixed prefix.
struct Prefixed {
    /// What it is, for the report.
    what: &'static str,
    /// The prefixes it starts with.
    prefixes: &'static [&'static str],
    /// The bytes that follow the prefix.
    body: fn(u8) -> bool,
    /// The fewest bytes that follow the prefix.
    min: usize,
    /// Whether exactly `min` bytes follow the prefix, with the word ending after them.
    exact: bool,
    /// What the bytes after the prefix hold besides their kind.
    holds: fn(&[u8]) -> bool,
}

/// The keys and tokens with a fixed prefix. A text is judged by the first rule with a prefix that
/// it starts with, so `sk-ant-` comes before `sk-`.
const PREFIXED: &[Prefixed] = &[
    Prefixed { what: "access key id", prefixes: &["AKIA", "ASIA", "ABIA", "ACCA"], body: is_upper_or_digit, min: 16, exact: true, holds: anything },
    Prefixed { what: "API key", prefixes: &["AIza"], body: is_base64url, min: 35, exact: true, holds: anything },
    Prefixed { what: "access token", prefixes: &["ghp_", "gho_", "ghu_", "ghr_"], body: is_alphanumeric, min: 36, exact: true, holds: anything },
    Prefixed { what: "fine-grained access token", prefixes: &["github_pat_"], body: is_word_byte, min: 82, exact: false, holds: anything },
    Prefixed { what: "personal access token", prefixes: &["glpat-"], body: is_base64url, min: 20, exact: false, holds: a_digit_or_uppercase },
    Prefixed { what: "access token", prefixes: &["hf_"], body: is_alphanumeric, min: 34, exact: true, holds: mixed_case },
    Prefixed { what: "access token", prefixes: &["npm_"], body: is_alphanumeric, min: 36, exact: true, holds: a_digit_or_uppercase },
    Prefixed { what: "access token", prefixes: &["ya29."], body: is_base64url, min: 30, exact: false, holds: a_digit_or_uppercase },
    Prefixed { what: "upload token", prefixes: &["pypi-AgE"], body: is_base64url, min: 50, exact: false, holds: anything },
    Prefixed {
        what: "bot, user or app token",
        prefixes: &["xoxa-", "xoxb-", "xoxe-", "xoxo-", "xoxp-", "xoxr-", "xoxs-", "xapp-"],
        body: is_alphanumeric_or_dash,
        min: 10,
        exact: false,
        holds: a_digit,
    },
    Prefixed { what: "API key", prefixes: &["gsk_"], body: is_alphanumeric, min: 52, exact: false, holds: mixed_case_and_digit },
    Prefixed { what: "API key", prefixes: &["xai-"], body: is_alphanumeric, min: 80, exact: false, holds: mixed_case_and_digit },
    Prefixed {
        what: "secret key",
        prefixes: &["sk_live_", "sk_test_", "rk_live_", "rk_test_"],
        body: is_alphanumeric,
        min: 24,
        exact: false,
        holds: anything,
    },
    Prefixed { what: "API key or token", prefixes: &["sk-ant-"], body: is_base64url, min: 20, exact: false, holds: a_digit_and_uppercase },
    Prefixed { what: "API key", prefixes: &["sk-"], body: is_base64url, min: 20, exact: false, holds: a_digit_and_uppercase },
];

/// Whether a key, token or header can start with each byte. The scan tries the rules only at
/// those bytes.
const STARTS: [bool; 256] = {
    let mut starts = [false; 256];
    let mut rule = 0;
    while rule < PREFIXED.len() {
        let mut prefix = 0;
        while prefix < PREFIXED[rule].prefixes.len() {
            starts[PREFIXED[rule].prefixes[prefix].as_bytes()[0] as usize] = true;
            prefix += 1;
        }
        rule += 1;
    }
    starts[JWT_START[0] as usize] = true;
    starts[PEM_BEGIN[0] as usize] = true;
    starts
};

fn is_upper_or_digit(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit()
}

fn is_alphanumeric(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

fn is_alphanumeric_or_dash(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

/// A letter, a digit, `_` or `-`: the bytes of base64url.
fn is_base64url(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

/// A letter, a digit or `_`.
fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// A byte of a name: a letter, a digit, `_`, `-` or `.`.
fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

/// A byte between two parts of a name.
fn is_separator(b: u8) -> bool {
    matches!(b, b'_' | b'-' | b'.')
}

/// A byte of an assigned value: a letter, a digit, `+`, `/`, `=`, `_` or `-`.
fn is_value_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-')
}

/// A byte of a type between a name and its value, as in `NAME: &'static str = "..."`.
fn is_type_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'&' | b'\'' | b'<' | b'>' | b':' | b'[' | b']' | b' ')
}

/// A byte of a constructor before a string literal, as in `Some(String::from("..."))`.
fn is_constructor_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'(')
}

fn is_quote(b: u8) -> bool {
    matches!(b, b'"' | b'\'' | b'`')
}

fn anything(_: &[u8]) -> bool {
    true
}

fn a_digit(bytes: &[u8]) -> bool {
    bytes.iter().any(u8::is_ascii_digit)
}

fn a_digit_or_uppercase(bytes: &[u8]) -> bool {
    bytes.iter().any(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
}

fn a_digit_and_uppercase(bytes: &[u8]) -> bool {
    bytes.iter().any(u8::is_ascii_digit) && bytes.iter().any(u8::is_ascii_uppercase)
}

fn mixed_case(bytes: &[u8]) -> bool {
    bytes.iter().any(u8::is_ascii_uppercase) && bytes.iter().any(u8::is_ascii_lowercase)
}

fn mixed_case_and_digit(bytes: &[u8]) -> bool {
    mixed_case(bytes) && bytes.iter().any(u8::is_ascii_digit)
}

/// The end of an installation token: 36 alphanumeric bytes or an app ID and a full JWT.
fn installation_token(text: &[u8], at: usize) -> Option<usize> {
    let end = at + run_len(text, at, is_alphanumeric);
    match text.get(end) {
        Some(b'_') if end > at => json_web_token_end(text, end + 1),
        tail if end - at == 36 && !tail.is_some_and(|b| is_base64url(*b)) => Some(end),
        _ => None,
    }
}

/// A byte of the user and password in a URL: a letter, a digit, or one of `-._~%!$&'()*+,;=`.
fn is_userinfo_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"-._~%!$&'()*+,;=".contains(&b)
}

/// A token shape in a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The byte it starts at.
    pub at: usize,
    /// The line it starts on, from 1.
    pub line: usize,
    /// What it looks like, without the value itself.
    pub what: String,
}

/// The token shapes in `text`, in order, the first [`MAX_PROBLEMS`] at most. `bare` allows an
/// assigned value outside quotes.
pub fn scan(text: &[u8], bare: bool) -> Vec<Finding> {
    scan_with(text, bare, &mut BareRun::default())
}

/// [`scan`], with `run` holding the value outside quotes it read last. `run` starts empty.
fn scan_with(text: &[u8], bare: bool, run: &mut BareRun) -> Vec<Finding> {
    let mut found = Vec::new();
    let mut at = 0;
    while found.len() < MAX_PROBLEMS
        && let Some(&b) = text.get(at)
    {
        if STARTS[usize::from(b)]
            && let Some((end, what)) = token_at(text, at)
        {
            found.push((at, what));
            at = end;
            continue;
        }
        if b == b':'
            && let Some((password, end)) = url_password(text, at)
        {
            found.push((password, "high-entropy password in a URL".to_owned()));
            at = end;
            continue;
        }
        if is_name_byte(b) && !at.checked_sub(1).and_then(|i| text.get(i)).is_some_and(|b| is_name_byte(*b)) {
            let end = at + run_len(text, at, is_name_byte);
            // A value that starts with a key or token is reported as that key or token.
            if let Some((value_start, value_end, word)) = assignment(text, at, end, bare, run)
                && token_at(text, value_start).is_none()
            {
                found.push((at, format!("high-entropy value assigned to {}", printed_name(text.get(at..end).unwrap_or_default(), word))));
                at = value_end;
                continue;
            }
        }
        at += 1;
    }
    with_lines(text, found)
}

/// The key, token or header that starts at `at`: where it ends and what it is.
fn token_at(text: &[u8], at: usize) -> Option<(usize, String)> {
    let rest = text.get(at..)?;
    if rest.starts_with(PEM_BEGIN) {
        return private_key(text, at + PEM_BEGIN.len());
    }
    if !starts_word(text, at) {
        return None;
    }
    if rest.starts_with(JWT_START) {
        return json_web_token_end(text, at).map(|end| (end, "JSON Web Token".to_owned()));
    }
    if rest.starts_with(b"ghs_") {
        return installation_token(text, at + 4).map(|end| (end, "access token starting with ghs_".to_owned()));
    }
    let (rule, prefix) = PREFIXED.iter().find_map(|rule| rule.prefixes.iter().find(|p| rest.starts_with(p.as_bytes())).map(|p| (rule, p)))?;
    let from = at + prefix.len();
    let len = run_len(text, from, rule.body);
    let fits = if rule.exact { len == rule.min && !text.get(from + len).is_some_and(|b| is_word_byte(*b)) } else { len >= rule.min };
    (fits && (rule.holds)(text.get(from..from + len)?)).then(|| (from + len, format!("{} starting with {prefix}", rule.what)))
}

/// Whether a word starts at `at`: the byte before it, if any, is not a letter, a digit, `_` or `-`,
/// or the bytes before it are an escape (`\n`, `\r` or `\t`) or a percent-encoded byte (`%3D`).
fn starts_word(text: &[u8], at: usize) -> bool {
    let before = |n: usize| at.checked_sub(n).and_then(|i| text.get(i)).copied();
    match before(1) {
        None => true,
        Some(b) if !is_base64url(b) => true,
        Some(b'n' | b'r' | b't') if before(2) == Some(b'\\') => true,
        Some(b) => b.is_ascii_hexdigit() && before(2).is_some_and(|c| c.is_ascii_hexdigit()) && before(3) == Some(b'%'),
    }
}

/// The password in a URL whose `://` starts at `at`, as in `scheme://user:password@host`, when it
/// looks random: where it starts and where the URL's user and password end. The first colon ends
/// the user, and the password may hold more colons.
fn url_password(text: &[u8], at: usize) -> Option<(usize, usize)> {
    if !text.get(at..)?.starts_with(b"://") {
        return None;
    }
    let user = at + 3;
    let colon = user + run_len(text, user, |b| is_userinfo_byte(b) && b != b':');
    if text.get(colon) != Some(&b':') {
        return None;
    }
    let password = colon + 1;
    let end = password + run_len(text, password, |b| is_userinfo_byte(b) || b == b':');
    (text.get(end) == Some(&b'@') && looks_random(text.get(password..end)?)).then_some((password, end + 1))
}

/// How a problem names the secret's `name`: the name itself, or the secret word it holds when it is
/// longer than twice [`MAX_NAME`], a part of it is longer than [`MAX_PRINTED_PART`], one part or
/// several next to each other look random, or it holds a key or token, so a value that runs into the
/// name is not printed.
fn printed_name(name: &[u8], word: &str) -> String {
    let is_token = |text: &[u8]| token_at(text, 0).is_some();
    let mut parts = name.split(|b| is_separator(*b));
    // The length comes first, so a name of many `-` is not checked at each byte.
    if name.len() > 2 * MAX_NAME
        || parts.any(|part| part.len() > MAX_PRINTED_PART || is_token(part))
        || holds_random_parts(name)
        || (0..name.len()).any(|at| name.get(at..).is_some_and(is_token))
    {
        format!("a name holding {word}")
    } else {
        String::from_utf8_lossy(name).into_owned()
    }
}

/// Whether one part of `name`, or several next to each other with the separators between them, look
/// random, as a UUID does.
fn holds_random_parts(name: &[u8]) -> bool {
    let separator_at = |i: usize| name.get(i).is_none_or(|b| is_separator(*b));
    (0..name.len())
        .filter(|start| start.checked_sub(1).is_none_or(separator_at))
        .any(|start| (start + MIN_VALUE..=name.len()).filter(|end| separator_at(*end)).any(|end| name.get(start..end).is_some_and(looks_random)))
}

/// The private-key header whose label starts at `from`, after `-----BEGIN `.
fn private_key(text: &[u8], from: usize) -> Option<(usize, String)> {
    let label_end = from + run_len(text, from, |b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ');
    let label = text.get(from..label_end)?;
    let header = contains(label, b"PRIVATE KEY") && text.get(label_end..)?.starts_with(PEM_DASHES);
    let description = match label {
        b"RSA PRIVATE KEY" => "private key header (RSA PRIVATE KEY)",
        b"OPENSSH PRIVATE KEY" => "private key header (OPENSSH PRIVATE KEY)",
        b"ENCRYPTED PRIVATE KEY" => "private key header (ENCRYPTED PRIVATE KEY)",
        b"PGP PRIVATE KEY BLOCK" => "private key header (PGP PRIVATE KEY BLOCK)",
        _ => "private key header",
    };
    header.then(|| (label_end + PEM_DASHES.len(), description.to_owned()))
}

/// The JSON Web Token that starts at `at`: a header and a payload that start with `eyJ`, and a
/// signature.
fn json_web_token_end(text: &[u8], at: usize) -> Option<usize> {
    let mut end = at;
    for (n, json) in [true, true, false].into_iter().enumerate() {
        if n > 0 {
            if text.get(end) != Some(&b'.') {
                return None;
            }
            end += 1;
        }
        if json {
            if !text.get(end..)?.starts_with(JWT_START) {
                return None;
            }
            end += JWT_START.len();
        }
        let len = run_len(text, end, is_base64url);
        if len < JWT_SEGMENT {
            return None;
        }
        end += len;
    }
    Some(end)
}

/// The range of the value assigned to the name at `start..end`, when the name holds one of
/// [`SECRET_WORDS`] and the value looks random, and the secret word the name holds. `bare` allows a
/// value outside quotes, and so does a name at the start of a string. `run` holds the value outside
/// quotes the scan read last.
fn assignment(text: &[u8], start: usize, end: usize, bare: bool, run: &mut BareRun) -> Option<(usize, usize, &'static str)> {
    // A name in quotes, as a JSON key is, or as an index is in `config["api_key"] = "..."`.
    let opening = start.checked_sub(1).and_then(|i| text.get(i)).copied().filter(|b| is_quote(*b));
    // The quotes hold a backslash each in JSON inside a string literal: `"{\"api_key\":\"...\"}"`.
    let escaped = opening.is_some() && start.checked_sub(2).and_then(|i| text.get(i)) == Some(&b'\\');
    let closing = if escaped && text.get(end) == Some(&b'\\') { end + 1 } else { end };
    let quoted_name = opening.is_some() && text.get(closing).copied() == opening;
    let mut after = if quoted_name { closing + 1 } else { end };
    let index = quoted_name && text.get(after) == Some(&b']');
    if index {
        after += 1;
    }
    let mut at = skip_blanks(text, after);
    let rest = text.get(at..)?;
    let colon = !index && rest.starts_with(b":") && !rest.starts_with(b"::") && !rest.starts_with(b":=");
    if !index && (rest.starts_with(b"=>") || rest.starts_with(b":=") || rest.starts_with(b"?=")) {
        at += 2;
    } else if (rest.starts_with(b"=") && !rest.starts_with(b"==") && !rest.starts_with(b"=>"))
        || colon
        || (quoted_name && !index && rest.starts_with(b","))
    {
        at += 1;
    } else {
        return None;
    }
    let word = secret_word(text.get(start..end)?)?;
    let bare = bare || (opening.is_some() && !quoted_name);
    let mut wrapped;
    (at, wrapped) = skip_to_value(text, at);
    if colon && !starts_value(text, at, false) {
        // A type between the name and the value, as in `NAME: &str = "..."`.
        let typed = typed_value(text, at);
        if starts_value(text, at, bare && !wrapped) {
            // Where a value may stand outside quotes, the text after the colon is either a value,
            // as in `client_secret: <value>`, or a type, as in `api_key: string = "..."`. A string
            // literal after the type, or a value that stands outside quotes after the colon, counts
            // when it looks random.
            if let Some((value_start, value_end)) = typed.and_then(|(next, _)| value_at(text, next, false, run)) {
                return Some((value_start, value_end, word));
            }
        } else {
            (at, wrapped) = typed?;
        }
    }
    let (value_start, value_end) = value_at(text, at, bare && !wrapped, run)?;
    let quoted = text.get(string_start(text, at)).is_some_and(|b| is_quote(*b));
    let other = !quoted
        && match text.get(value_end) {
            // In inline code, the word after a colon or a space can be the name of a type:
            // `token: Sha256TokenHeader`.
            Some(b'`') => value_start == at && at.checked_sub(1).and_then(|i| text.get(i)) != Some(&b'='),
            // Outside a string a backslash, and in a string two of them, are part of a path or of a
            // user's name.
            Some(b'\\') => opening.is_none() || quoted_name || text.get(value_end + 1) == Some(&b'\\'),
            _ => false,
        };
    (!other).then_some((value_start, value_end, word))
}

/// The range of the value that starts at `at`, a string literal or with `bare` a value outside
/// quotes, when it looks random. A string literal may open and close with one quote or with three,
/// as TOML and Python strings do, and in three quotes the value may sit on a line of its own. In
/// JSON inside a string literal, a backslash comes before each quote. A value outside quotes is read
/// into `run`.
fn value_at(text: &[u8], at: usize, bare: bool, run: &mut BareRun) -> Option<(usize, usize)> {
    let mut at = string_start(text, at);
    let escaped = at.checked_sub(1).and_then(|i| text.get(i)) == Some(&b'\\');
    let Some(quote) = text.get(at).copied().filter(|b| is_quote(*b)) else {
        if !bare {
            return None;
        }
        let value_start = skip_scheme(text, at);
        run.move_to(text, value_start);
        let closed = text.get(run.end).is_none_or(|b| BARE_VALUE_ENDS.contains(b));
        return (closed && run.bytes.look_random()).then_some((value_start, run.end));
    };
    let quotes = if text.get(at..).is_some_and(|rest| rest.starts_with(&[quote; 3])) { 3 } else { 1 };
    let continuations = quotes == 3 && quote == b'"';
    at += quotes;
    if quotes == 3 {
        at = skip_line_break(text, at, continuations);
    }
    let value_start = skip_scheme(text, at);
    let mut value_end = value_start + run_len(text, value_start, is_quoted_value_byte);
    let mut continued = None;
    if continuations {
        while let Some(next) = continuation_end(text, value_end) {
            let next = skip_line_break(text, next, true);
            let end = next + run_len(text, next, is_quoted_value_byte);
            if next == end {
                break;
            }
            let first = text.get(value_start..value_end)?;
            continued.get_or_insert_with(|| ByteCounts::of(first)).extend(text.get(next..end)?);
            value_end = end;
        }
    }
    let close = match quotes {
        3 => skip_line_break(text, value_end, continuations),
        _ if escaped && text.get(value_end) == Some(&b'\\') => value_end + 1,
        _ => value_end,
    };
    let closed = text.get(close..close + quotes).is_some_and(|close| close.iter().all(|b| *b == quote));
    let random = || continued.map_or_else(|| text.get(value_start..value_end).is_some_and(looks_random), |bytes| bytes.look_random());
    (closed && random()).then_some((value_start, value_end))
}

fn is_quoted_value_byte(b: u8) -> bool {
    is_value_byte(b) || QUOTED_VALUE_EXTRA.contains(&b)
}

/// The value outside quotes that the scan read last. In `password=password=...` the value of each
/// name runs to the same end, so for the next name the scan takes the bytes before its value off the
/// counts and does not read the rest of the run again.
#[derive(Default)]
struct BareRun {
    /// Where the value starts.
    start: usize,
    /// Where the run of value bytes ends.
    end: usize,
    /// The bytes of the value.
    bytes: ByteCounts,
    /// How many bytes the scan has added to or taken off the counts.
    #[cfg(test)]
    counted: usize,
}

impl BareRun {
    /// Makes this the value that starts at `start`.
    fn move_to(&mut self, text: &[u8], start: usize) {
        if (self.start..self.end).contains(&start) {
            let passed = text.get(self.start..start).unwrap_or_default();
            passed.iter().for_each(|b| self.bytes.remove(*b));
            #[cfg(test)]
            {
                self.counted += passed.len();
            }
        } else {
            self.end = start + run_len(text, start, is_value_byte);
            let value = text.get(start..self.end).unwrap_or_default();
            self.bytes = ByteCounts::of(value);
            #[cfg(test)]
            {
                self.counted += value.len();
            }
        }
        self.start = start;
    }
}

/// Where the value after a type that starts at `at` and the `=` after it starts, as in
/// `NAME: &str = "..."`, and whether a line break comes before the value.
fn typed_value(text: &[u8], at: usize) -> Option<(usize, bool)> {
    let ty = text.get(at..)?.iter().take(MAX_TYPE).take_while(|b| is_type_byte(**b)).count();
    let rest = text.get(at + ty..)?;
    if !rest.starts_with(b"=") || rest.starts_with(b"==") || rest.starts_with(b"=>") {
        return None;
    }
    Some(skip_to_value(text, at + ty + 1))
}

/// The first of [`SECRET_WORDS`] that `name`, or the last [`MAX_NAME`] characters of a longer one,
/// holds, when its last part is none of [`NOT_SECRET_ENDINGS`].
fn secret_word(name: &[u8]) -> Option<&'static str> {
    let mut passed = name.iter().filter(|b| !is_separator(**b)).count().saturating_sub(MAX_NAME);
    let mut word = [0; MAX_NAME];
    // Whether each byte of `word` starts a part of the name.
    let mut starts = [false; MAX_NAME];
    let mut len = 0;
    let mut previous: Option<u8> = None;
    for &b in name {
        if is_separator(b) {
            previous = None;
            continue;
        }
        let part_start = previous.is_none_or(|p| p.is_ascii_lowercase() && b.is_ascii_uppercase());
        previous = Some(b);
        if passed > 0 {
            passed -= 1;
            continue;
        }
        *word.get_mut(len)? = b.to_ascii_lowercase();
        *starts.get_mut(len)? = part_start;
        len += 1;
    }
    let word_bytes = word.get(..len)?;
    let found = SECRET_WORDS.iter().find(|w| contains(word_bytes, w.as_bytes()))?;
    let ending = NOT_SECRET_ENDINGS
        .iter()
        .any(|e| word_bytes.ends_with(e.as_bytes()) && len.checked_sub(e.len()).and_then(|i| starts.get(i)).copied().unwrap_or(false));
    (!ending).then_some(*found)
}

/// Whether an assigned value looks random, as [`ByteCounts::look_random`] judges it.
fn looks_random(value: &[u8]) -> bool {
    value.len() >= MIN_VALUE && ByteCounts::of(value).look_random()
}

/// How often a value holds each byte.
struct ByteCounts {
    counts: [usize; 256],
    /// How many bytes the value holds.
    len: usize,
}

impl Default for ByteCounts {
    fn default() -> Self {
        Self { counts: [0; 256], len: 0 }
    }
}

impl ByteCounts {
    fn of(value: &[u8]) -> Self {
        let mut bytes = Self::default();
        bytes.extend(value);
        bytes
    }

    fn extend(&mut self, value: &[u8]) {
        self.len += value.len();
        value.iter().for_each(|b| self.counts[usize::from(*b)] += 1);
    }

    /// Takes one `b` off the counts, which hold it.
    fn remove(&mut self, b: u8) {
        self.counts[usize::from(b)] -= 1;
        self.len -= 1;
    }

    /// How many of the value's bytes pass `test`.
    fn count(&self, test: impl Fn(&u8) -> bool) -> usize {
        (0..=u8::MAX).zip(&self.counts).filter(|(b, _)| test(b)).map(|(_, count)| count).sum()
    }

    /// Whether the bytes look random: at least [`MIN_HEX_VALUE`] hexadecimal digits, with `-`
    /// between them as in a UUID, that hold a digit and a letter with an entropy of at least
    /// [`MIN_HEX_ENTROPY`]; at least [`MIN_VALUE`] characters that mix uppercase letters, lowercase
    /// letters and digits with an entropy of at least [`MIN_ENTROPY`]; or at least
    /// [`MIN_ONE_CASE_VALUE`] digits and letters of one case, with both, and an entropy of at least
    /// [`MIN_ONE_CASE_ENTROPY`].
    fn look_random(&self) -> bool {
        let len = self.len;
        if len < MIN_VALUE {
            return false;
        }
        let digits = self.count(u8::is_ascii_digit);
        let upper = self.count(u8::is_ascii_uppercase);
        let lower = self.count(u8::is_ascii_lowercase);
        if digits == 0 || upper + lower == 0 {
            return false;
        }
        let hex = self.count(u8::is_ascii_hexdigit);
        if hex >= MIN_HEX_VALUE && hex + self.count(|b| *b == b'-') == len && self.entropy(u8::is_ascii_hexdigit) >= MIN_HEX_ENTROPY {
            return true;
        }
        if upper > 0 && lower > 0 {
            return self.entropy(|_| true) >= MIN_ENTROPY;
        }
        digits + upper + lower == len && len >= MIN_ONE_CASE_VALUE && self.entropy(|_| true) >= MIN_ONE_CASE_ENTROPY
    }

    /// The Shannon entropy of the bytes that pass `test`, in bits per byte.
    fn entropy(&self, test: impl Fn(&u8) -> bool) -> f64 {
        let len = self.count(&test) as f64;
        (0..=u8::MAX)
            .zip(&self.counts)
            .filter(|(b, count)| **count > 0 && test(b))
            .map(|(_, count)| {
                let p = *count as f64 / len;
                -p * p.log2()
            })
            .sum()
    }
}

/// Where the quote of a string literal that starts at `at` is, past one of [`CONSTRUCTORS`] such as
/// `String::from(` with the spaces and line breaks after its parentheses, a prefix such as `r#`, `b`
/// or `f`, and a backslash before the quote, or `at` when no string literal starts there.
fn string_start(text: &[u8], at: usize) -> usize {
    let (mut from, mut next) = (at, at);
    let (mut letters_left, mut blanks_left) = (MAX_CONSTRUCTOR, MAX_CONSTRUCTOR_BLANKS);
    // The innermost constructor decides, so each parenthesis replaces what the ones before it gave.
    loop {
        let rest = text.get(next..).unwrap_or_default();
        let path = rest.get(..rest.iter().take(letters_left).take_while(|b| is_constructor_byte(**b) && **b != b'(').count()).unwrap_or_default();
        if path.len() >= letters_left || rest.get(path.len()) != Some(&b'(') {
            break;
        }
        letters_left -= path.len() + 1;
        next += path.len() + 1;
        let blanks = text.get(next..).unwrap_or_default().iter().take(blanks_left).take_while(|b| b.is_ascii_whitespace()).count();
        blanks_left -= blanks;
        next += blanks;
        let holds_value =
            CONSTRUCTORS.iter().any(|c| path.strip_suffix(c.as_bytes()).is_some_and(|before| !before.last().is_some_and(|b| is_word_byte(*b))));
        from = if holds_value { next } else { at };
    }
    let letters =
        text.get(from..).unwrap_or_default().iter().take(2).take_while(|b| matches!(b.to_ascii_lowercase(), b'b' | b'f' | b'r' | b'u')).count();
    let mut quote = from + letters;
    if letters > 0 {
        quote += run_len(text, quote, |b| b == b'#');
    }
    if text.get(quote) == Some(&b'\\') {
        quote += 1;
    }
    if text.get(quote).is_some_and(|b| is_quote(*b)) { quote } else { at }
}

/// Whether a value starts at `at`: a string literal, or with `bare` a value byte.
fn starts_value(text: &[u8], at: usize, bare: bool) -> bool {
    text.get(string_start(text, at)).is_some_and(|b| is_quote(*b)) || (bare && text.get(at).is_some_and(|b| is_value_byte(*b)))
}

/// `at` past an authorization scheme (`Bearer` or `Basic`) and the blanks after it.
fn skip_scheme(text: &[u8], at: usize) -> usize {
    for scheme in [b"bearer ".as_slice(), b"basic ".as_slice()] {
        if text.get(at..at + scheme.len()).is_some_and(|word| word.eq_ignore_ascii_case(scheme)) {
            return skip_blanks(text, at + scheme.len());
        }
    }
    at
}

/// `at` past the spaces and tabs there and, when a line break follows them, past every space, tab
/// and line break, and whether it passed a line break. A value after a line break counts only as a
/// string literal.
fn skip_to_value(text: &[u8], at: usize) -> (usize, bool) {
    let at = skip_blanks(text, at);
    if text.get(at).is_some_and(|b| matches!(b, b'\r' | b'\n')) {
        (at + run_len(text, at, |b| matches!(b, b' ' | b'\t' | b'\r' | b'\n')), true)
    } else {
        (at, false)
    }
}

/// `at` past every space, tab, line break and TOML line continuation there.
/// A continuation is a backslash followed by a line break with only spaces or tabs in between.
fn skip_line_break(text: &[u8], mut at: usize, continuations: bool) -> usize {
    loop {
        at += run_len(text, at, |b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'));
        match continuations.then(|| continuation_end(text, at)).flatten() {
            Some(next) => at = next,
            None => return at,
        }
    }
}

fn continuation_end(text: &[u8], at: usize) -> Option<usize> {
    if text.get(at) != Some(&b'\\') {
        return None;
    }
    let line = skip_blanks(text, at + 1);
    matches!(text.get(line), Some(b'\r' | b'\n')).then(|| line + run_len(text, line, |b| matches!(b, b' ' | b'\t' | b'\r' | b'\n')))
}

/// `at` past the spaces and tabs there.
fn skip_blanks(text: &[u8], at: usize) -> usize {
    at + run_len(text, at, |b| b == b' ' || b == b'\t')
}

/// How many bytes from `from` on pass `test`.
fn run_len(text: &[u8], from: usize, test: impl Fn(u8) -> bool) -> usize {
    text.get(from..).map_or(0, |rest| rest.iter().take_while(|b| test(**b)).count())
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || haystack.windows(needle.len()).any(|w| w == needle)
}

/// The findings at the byte offsets in `found`, which are in order, with their line numbers.
fn with_lines(text: &[u8], found: Vec<(usize, String)>) -> Vec<Finding> {
    let mut line = 1;
    let mut counted = 0;
    found
        .into_iter()
        .map(|(at, what)| {
            line += text.get(counted..at).unwrap_or_default().iter().filter(|b| **b == b'\n').count();
            counted = at;
            Finding { at, line, what }
        })
        .collect()
}

/// The ASCII characters of `text` from byte `offset` on read as UTF-16 in one byte order, one byte
/// each, with every other character written as a zero byte, into `out`.
fn utf16_ascii(text: &[u8], offset: usize, big_endian: bool, out: &mut Vec<u8>) {
    out.clear();
    out.extend(text.get(offset..).unwrap_or_default().as_chunks::<2>().0.iter().map(|pair| {
        let unit = if big_endian { u16::from_be_bytes(*pair) } else { u16::from_le_bytes(*pair) };
        u8::try_from(unit).ok().filter(u8::is_ascii).unwrap_or(0)
    }));
}

/// The token shapes in a file's `text`, which is also read as UTF-16 in both byte orders, from the
/// first byte and from the second, when it holds a zero byte. `wide` is a buffer the caller reuses.
fn file_findings(text: &[u8], bare: bool, wide: &mut Vec<u8>) -> Vec<Finding> {
    let mut found = scan(text, bare);
    if text.contains(&0) {
        for (offset, big_endian) in [(0, false), (0, true), (1, false), (1, true)] {
            utf16_ascii(text, offset, big_endian, wide);
            // The byte of the file that holds the character: two readings that find the same token
            // find it at the same byte.
            found.extend(scan(wide, bare).into_iter().map(|f| Finding { at: offset + 2 * f.at + usize::from(big_endian), ..f }));
        }
        // Two readings can count different lines before a token. When the reading that the file's byte
        // order mark names finds the token, it is the first of the two and its line is kept; it finds
        // tokens at even bytes in little-endian text and at odd bytes in big-endian text. Otherwise
        // both lines are listed.
        let marked = match text {
            [0xFF, 0xFE, ..] => Some(0),
            [0xFE, 0xFF, ..] => Some(1),
            _ => None,
        };
        found.sort_by(|a, b| (a.at, &a.what).cmp(&(b.at, &b.what)));
        found.dedup_by(|a, b| (a.at, &a.what) == (b.at, &b.what) && (a.line == b.line || marked == Some(a.at % 2)));
    }
    found
}

/// Whether an assigned value in the file at `path` may stand outside quotes: everywhere but in
/// Rust, TOML and JSON files.
fn allows_bare_values(path: &str) -> bool {
    let extension = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or_default();
    !LITERAL_VALUE_EXTENSIONS.iter().any(|e| e.eq_ignore_ascii_case(extension))
}

/// The problem with a file reached through a folder link that leads out of the repository.
const OUTSIDE: &str = "reached through a symbolic link that leads out of the repository, so the check did not read it";

/// Reads the files of one check into a buffer it reuses.
struct Reader {
    /// The repository root with its symbolic links resolved.
    real_root: PathBuf,
    /// The largest file it reads.
    limit: u64,
    /// The last folder it checked, and whether that folder is inside the repository once its
    /// symbolic links are resolved.
    folder: Option<(PathBuf, bool)>,
    /// The file it read last.
    text: Vec<u8>,
}

impl Reader {
    /// Reads `file`, at `path`, into `self.text`: a symbolic link as the path it holds, a regular
    /// file as its bytes. `Ok(false)` when the file is not on disk, as a tracked file that was
    /// deleted is not.
    fn read(&mut self, path: &Path, file: &GitFile) -> Result<bool, String> {
        self.text.clear();
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                if file.sparse {
                    return Err("not checked out (sparse checkout), so the check cannot read it".to_owned());
                }
                // A folder above the missing file may now be a link that leads out of the
                // repository; the nearest one that exists tells.
                return match path.ancestors().skip(1).find(|a| a.exists()) {
                    Some(folder) if !self.inside(folder)? => Err(OUTSIDE.to_owned()),
                    _ => Ok(false),
                };
            }
            Err(e) => return Err(format!("cannot be read: {e}")),
        };
        if let Some(folder) = path.parent()
            && !self.inside(folder)?
        {
            return Err(OUTSIDE.to_owned());
        }
        if meta.is_symlink() {
            let target = std::fs::read_link(path).map_err(|e| format!("cannot be read: {e}"))?;
            self.text.extend_from_slice(target.to_string_lossy().as_bytes());
            return Ok(true);
        }
        if !meta.is_file() {
            return Err("not a regular file or a symbolic link, so the check did not read it".to_owned());
        }
        if meta.len() > self.limit {
            return Err(format!("{} bytes, more than the {} bytes the check reads", meta.len(), self.limit));
        }
        let handle = std::fs::File::open(path).map_err(|e| format!("cannot be read: {e}"))?;
        handle.take(self.limit.saturating_add(1)).read_to_end(&mut self.text).map_err(|e| format!("cannot be read: {e}"))?;
        if u64::try_from(self.text.len()).unwrap_or(u64::MAX) > self.limit {
            return Err(format!("more than the {} bytes the check reads", self.limit));
        }
        Ok(true)
    }

    /// Whether `folder` is inside the repository once its symbolic links are resolved.
    fn inside(&mut self, folder: &Path) -> Result<bool, String> {
        if let Some((last, inside)) = &self.folder
            && last == folder
        {
            return Ok(*inside);
        }
        let inside = std::fs::canonicalize(folder).map_err(|e| format!("cannot be read: {e}"))?.starts_with(&self.real_root);
        self.folder = Some((folder.to_path_buf(), inside));
        Ok(inside)
    }
}

/// Reads each of `files` (as [`layers::git_files`] lists them for `root`), at most `limit` bytes
/// each: how many it read, and at most [`MAX_PROBLEMS`] problems.
fn check_files(root: &Path, files: &[GitFile], limit: u64) -> Result<(usize, Vec<String>), String> {
    let real_root = std::fs::canonicalize(root).map_err(|e| format!("read {}: {e}", root.display()))?;
    let mut reader = Reader { real_root, limit, folder: None, text: Vec::new() };
    let mut wide = Vec::new();
    let mut read = 0;
    let mut problems = Vec::new();
    // A submodule's files are in its own repository.
    for file in files.iter().filter(|f| !f.submodule) {
        match reader.read(&root.join(&file.path), file) {
            Ok(true) => {
                read += 1;
                let found = file_findings(&reader.text, allows_bare_values(&file.path), &mut wide);
                problems.extend(found.into_iter().map(|f| format!("{}:{}: {}", file.path, f.line, f.what)));
            }
            Ok(false) => {}
            Err(problem) => problems.push(format!("{}: {problem}", file.path)),
        }
        if problems.len() >= MAX_PROBLEMS {
            problems.truncate(MAX_PROBLEMS);
            break;
        }
    }
    Ok((read, problems))
}

/// Runs the check over the repository at `root`.
pub fn run(root: &Path, log: &mut StepLog) -> Result<(), String> {
    log.command("cargo xtask secrets");
    let output_dirs = layers::output_dirs(&workspace::metadata(root)?)?;
    let files = layers::git_files(root, &output_dirs)?;
    let (read, problems) = check_files(root, &files, MAX_FILE_BYTES)?;
    if problems.is_empty() {
        println!("secrets: {read} {} read, no token shape found", if read == 1 { "file" } else { "files" });
        Ok(())
    } else {
        let stopped = if problems.len() == MAX_PROBLEMS { " (reporting limit reached; there may be more)" } else { "" };
        let noun = if problems.len() == 1 { "problem" } else { "problems" };
        Err(format!("secrets: {} {noun}{stopped}:\n  {}", problems.len(), problems.join("\n  ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE62: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    const BASE64URL: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-";
    const BASE64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    const UPPER_DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    const LOWER_DIGITS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    const PUNCTUATED: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!#$%&*?@^~";
    const DIGITS: &[u8] = b"0123456789";
    const HEX: &[u8] = b"0123456789abcdef";
    const MIXED_HEX: &[u8] = b"0123456789abcdefABCDEF";

    /// A folder the test removes when it ends, however it ends.
    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `len` characters from `alphabet`, the same for the same `seed`. The tests build every token
    /// with it, so no file holds one.
    fn random(len: usize, seed: u64, alphabet: &[u8]) -> String {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                char::from(alphabet[(state % alphabet.len() as u64) as usize])
            })
            .collect()
    }

    #[test]
    fn finds_each_token_shape_on_its_line() {
        let jwt_start = ["ey", "J"].concat();
        let shapes = [
            (format!("{}{}", ["AK", "IA"].concat(), random(16, 1, UPPER_DIGITS)), "AKIA"),
            (format!("{}{}", ["AS", "IA"].concat(), random(16, 2, UPPER_DIGITS)), "ASIA"),
            (format!("{}{}", ["AI", "za"].concat(), random(35, 3, BASE64URL)), "AIza"),
            (format!("{}{}", ["gh", "p_"].concat(), random(36, 4, BASE62)), "ghp_"),
            (format!("{}{}", ["gh", "s_"].concat(), random(36, 5, BASE62)), "ghs_"),
            (format!("{}{}", ["github", "_pat_"].concat(), random(82, 6, BASE62)), "github_pat_"),
            (format!("{}{}-{}-{}", ["xo", "xb-"].concat(), random(12, 7, DIGITS), random(13, 8, DIGITS), random(24, 9, BASE62)), "xoxb-"),
            (format!("{}{}", ["sk", "_live_"].concat(), random(24, 10, BASE62)), "sk_live_"),
            (format!("{}{}", ["rk", "_test_"].concat(), random(30, 11, BASE62)), "rk_test_"),
            (format!("{}api03-{}", ["sk", "-ant-"].concat(), random(93, 12, BASE64URL)), "sk-ant-"),
            (format!("{}proj-{}", ["sk", "-"].concat(), random(120, 13, BASE64URL)), "sk-"),
            (format!("{}{}", ["sk", "-"].concat(), random(48, 14, BASE62)), "sk-"),
            (format!("{}{}", ["gs", "k_"].concat(), random(52, 18, BASE62)), "gsk_"),
            (format!("{}{}", ["xa", "i-"].concat(), random(80, 19, BASE62)), "xai-"),
            (format!("{}{}", ["glp", "at-"].concat(), random(20, 25, BASE62)), "glpat-"),
            (format!("{}{}", ["h", "f_"].concat(), random(34, 26, LETTERS)), "hf_"),
            (format!("{}{}", ["np", "m_"].concat(), random(36, 27, BASE62)), "npm_"),
            (format!("{}{}", ["ya", "29."].concat(), random(60, 28, BASE64URL)), "ya29."),
            (format!("{}{}", ["pypi-", "AgE"].concat(), random(70, 29, BASE64URL)), "pypi-AgE"),
            (format!("{}1-{}-{}", ["xa", "pp-"].concat(), random(11, 32, UPPER_DIGITS), random(13, 33, DIGITS)), "xapp-"),
            // After an escape and after a percent-encoded byte.
            (format!("line\\n{}{}", ["gh", "p_"].concat(), random(36, 34, BASE62)), "ghp_"),
            (format!("key%3D{}{}", ["AI", "za"].concat(), random(35, 35, BASE64URL)), "AIza"),
            (
                format!("{jwt_start}{}.{jwt_start}{}.{}", random(30, 15, BASE64URL), random(60, 16, BASE64URL), random(43, 17, BASE64URL)),
                "JSON Web Token",
            ),
            // An installation token that holds the app's id and a JSON Web Token.
            (
                format!(
                    "{}123456_{jwt_start}{}.{jwt_start}{}.{}",
                    ["gh", "s_"].concat(),
                    random(30, 51, BASE64URL),
                    random(300, 52, BASE64URL),
                    random(86, 53, BASE64URL)
                ),
                "ghs_",
            ),
            (["-----BEGIN ", "RSA PRIVATE KEY", "-----"].concat(), "RSA PRIVATE KEY"),
            (["-----BEGIN ", "OPENSSH PRIVATE KEY", "-----"].concat(), "OPENSSH PRIVATE KEY"),
            (["-----BEGIN ", "ENCRYPTED PRIVATE KEY", "-----"].concat(), "ENCRYPTED PRIVATE KEY"),
            (["-----BEGIN ", "PGP PRIVATE KEY BLOCK", "-----"].concat(), "PGP PRIVATE KEY BLOCK"),
        ];
        let text: String = shapes.iter().map(|(shape, _)| format!("let value = \"{shape}\";\n")).collect();
        let found = scan(text.as_bytes(), false);
        assert_eq!(found.len(), shapes.len(), "{found:?}");
        for (n, ((_, name), found)) in shapes.iter().zip(&found).enumerate() {
            assert_eq!(found.line, n + 1, "{found:?}");
            assert!(found.what.contains(name), "line {}: {found:?}", n + 1);
        }
    }

    #[test]
    fn unknown_private_key_labels_use_a_fixed_description() {
        let label = format!("{} PRIVATE KEY", "EXAMPLE ".repeat(256));
        let text = ["-----BEGIN ", &label, "-----"].concat();
        let found = scan(text.as_bytes(), false);
        assert_eq!(found, [Finding { at: 0, line: 1, what: "private key header".into() }]);
    }

    #[test]
    fn passes_text_that_only_resembles_a_token() {
        let value = random(40, 20, BASE62);
        let lines = [
            "disk-utilization-monitoring-dashboard".to_owned(),
            format!("{}learn-model-selection-guide-for-beginners", ["sk", "-"].concat()),
            format!("{}v2-migration-notes-2024", ["sk", "-"].concat()),
            format!("{}model_card_for_the_small_variant", ["h", "f_"].concat()),
            format!("token_hash = \"{}\"", random(64, 25, HEX)),
            format!("secret_sha256 = \"{}\"", random(64, 26, HEX)),
            format!("password_digest = \"{}\"", random(64, 27, HEX)),
            format!("tokenId = \"{value}\""),
            format!("token = \"token-refresh-handler-version-{}\"", random(4, 28, DIGITS)),
            "DATABASE_URL=postgres://user:password@localhost:5432/app".to_owned(),
            "line\\nghost_writer_mode".to_owned(),
            format!("{}{}", ["AK", "IA"].concat(), random(15, 21, UPPER_DIGITS)),
            format!("{}{}", ["AK", "IA"].concat(), random(17, 22, UPPER_DIGITS)),
            format!("x{}{}", ["AK", "IA"].concat(), random(16, 23, UPPER_DIGITS)),
            format!("{}your-token-goes-here", ["xo", "xb-"].concat()),
            ["-----BEGIN ", "PUBLIC KEY", "-----"].concat(),
            ["-----BEGIN ", "CERTIFICATE", "-----"].concat(),
            format!("{}{}", ["ey", "J"].concat(), random(40, 24, BASE64URL)),
            format!("token = \"{}A1\"", "a".repeat(30)),
            "SECRET=APP_SETTINGS_SECRET_NAME".to_owned(),
            format!("token_id = \"{value}\""),
            format!("secret_name = \"{value}\""),
            format!("cache = \"{value}\""),
            format!("password = \"{value}.json\""),
            format!("if password == \"{value}\""),
            format!("api_key::{value}"),
            format!("password: str = {value}"),
            // A call that holds no string literal, calls that take a name or a path, types in inline
            // code, a path outside quotes, and a long name that ends in `id`.
            format!("password = decrypt({value})"),
            "let credential = keyring.get(\"App/Profiles/DefaultEntry2\");".to_owned(),
            "let credentials = PathBuf::from(\"/etc/App/Profiles2/Default\");".to_owned(),
            "let credential = Some(\n    keyring.get(\n        \"App/Profiles/DefaultEntry2\",\n    ),\n);".to_owned(),
            "/// Set `authorization: Sha256AuthorizationHeader` first.".to_owned(),
            "Use `type AccessToken = OAuth2AccessTokenResponse`.".to_owned(),
            "private_key=Certificates2024ProductionEast\\server.pem".to_owned(),
            "let line = \"private_key=Certificates2024ProductionEast\\\\server.pem\";".to_owned(),
            format!("spring.security.oauth2.client.registration.azure-active-directory.secret-id={value}"),
            format!("{}Installation_token_format_and_length_since_2026", ["gh", "s_"].concat()),
            format!("{}Example_{}{}", ["gh", "s_"].concat(), ["ey", "J"].concat(), "A".repeat(40)),
        ];
        for line in &lines {
            for bare in [false, true] {
                assert_eq!(scan(line.as_bytes(), bare), [], "{line}");
            }
        }
    }

    #[test]
    fn finds_high_entropy_values_assigned_to_secret_names() {
        let value = random(40, 30, BASE62);
        let hex = random(64, 31, HEX);
        let cases = [
            (format!("API_TOKEN={value}"), true, "API_TOKEN"),
            (format!("export ACCESS_KEY=\"{value}\""), true, "ACCESS_KEY"),
            (format!("  client_secret: {value}"), true, "client_secret"),
            (format!("Authorization: Bearer {value}"), true, "Authorization"),
            (format!("run --api-key={value} --verbose"), true, "--api-key"),
            (format!("{{\"refreshToken\": \"{value}\"}}"), false, "refreshToken"),
            (format!("api_key = '{value}'"), false, "api_key"),
            (format!("const SIGNING_SECRET: &str = \"{value}\";"), false, "SIGNING_SECRET"),
            (format!("let password = r#\"{value}\"#;"), false, "password"),
            (format!("headers.push((\"private_key\", \"{value}\"));"), false, "private_key"),
            (format!("let header = \"Authorization: Bearer {value}\";"), false, "Authorization"),
            (format!("webhook_secret = \"{hex}\""), false, "webhook_secret"),
            (format!("{{\n  \"api_key\":\n    \"{value}\"\n}}"), false, "api_key"),
            (format!("const SIGNING_SECRET: &str =\r\n    \"{value}\";"), false, "SIGNING_SECRET"),
            (format!("password = \"{}\"", random(24, 32, PUNCTUATED)), false, "password"),
            (
                format!(
                    "api_key = \"{}-{}-{}-{}-{}\"",
                    random(8, 33, HEX),
                    random(4, 34, HEX),
                    random(4, 35, HEX),
                    random(4, 36, HEX),
                    random(12, 37, HEX)
                ),
                false,
                "api_key",
            ),
            (format!("client_secret = \"{}\"", random(40, 38, LOWER_DIGITS)), false, "client_secret"),
            (format!("TOTP_SECRET={}", random(32, 39, UPPER_DIGITS)), true, "TOTP_SECRET"),
            (format!("config[\"api_key\"] = \"{value}\""), false, "api_key"),
            (format!("os.environ['API_TOKEN'] = '{value}'"), true, "API_TOKEN"),
            (format!("Protocol=https;AccountName=demo;AccountKey={}==;Suffix=example", random(86, 40, BASE64)), true, "AccountKey"),
            (format!("CLIENT_SECRET_ANDROID = \"{value}\""), false, "CLIENT_SECRET_ANDROID"),
            (format!("DATABASE_URL=postgres://admin:{value}@db:5432/app"), true, "password in a URL"),
            // Only the first colon separates the user from the password.
            (format!("DATABASE_URL=postgres://admin:{}:{}@db/app", random(20, 42, BASE62), random(20, 43, BASE62)), true, "password in a URL"),
            // A type annotation before the value where a value may stand outside quotes.
            (format!("const api_key: string = \"{value}\";"), true, "api_key"),
            (format!("client_secret: {value}=\n\"other\": \"x\""), true, "client_secret"),
            // Hexadecimal digits in both cases, too short for the hexadecimal rule.
            (format!("token = \"{}\"", random(24, 44, MIXED_HEX)), false, "token"),
            (format!("run --secret-{value}={hex}"), true, "a name holding secret"),
            // A key inside the name that is too short to look random on its own.
            (format!("prod_{}{}_token = \"{value}\"", ["AK", "IA"].concat(), random(16, 49, UPPER_DIGITS)), false, "a name holding token"),
            (format!("prod_{}{}_token = \"{value}\"", ["sk", "_live_"].concat(), random(24, 50, LOWER_DIGITS)), false, "a name holding token"),
            // An escape or a closing backtick after a value outside quotes.
            (format!("let header = \"Authorization: Bearer {value}\\r\\n\";"), false, "Authorization"),
            (format!("Run it with `API_TOKEN={value}`."), true, "API_TOKEN"),
            (format!("Send `Authorization: Bearer {value}`."), true, "Authorization"),
            // JSON inside a string literal.
            (format!("let body = \"{{\\\"api_key\\\":\\\"{value}\\\"}}\";"), false, "api_key"),
            (format!("body = '{{\\\"password\\\": \\\"{value}\\\"}}'"), true, "password"),
            // A UUID inside the name.
            (format!("run --secret-{}-{}-{}={hex}", random(8, 54, HEX), random(12, 55, HEX), random(12, 56, HEX)), true, "a name holding secret"),
            // A string literal in a constructor.
            (format!("let api_key = String::from(\"{value}\");"), false, "api_key"),
            (format!("Config {{ client_secret: Some(String::from(\"{value}\")) }}"), false, "client_secret"),
            (format!("const TOKEN: HeaderValue = HeaderValue::from_static(r#\"{value}\"#);"), false, "TOKEN"),
            // Spaces and line breaks after the parentheses of a constructor.
            (format!("let api_key = String::from( \"{value}\");"), false, "api_key"),
            (format!("let api_key = String::from(\n    \"{value}\",\n);"), false, "api_key"),
            (format!("let client_secret = Some(\r\n\tString::from(\r\n\t\t\"{value}\",\r\n\t),\r\n);"), false, "client_secret"),
            // More than 64 letters before the end of the name.
            (
                format!("spring.security.oauth2.client.registration.azure-active-directory.client-secret={value}"),
                true,
                "spring.security.oauth2.client.registration.azure-active-directory.client-secret",
            ),
            // TOML's and Python's strings in three quotes.
            (format!("password = \"\"\"{value}\"\"\""), false, "password"),
            (format!("password = '''{value}'''"), false, "password"),
            (format!("password = \"\"\"\n{value}\"\"\""), false, "password"),
            (format!("password = '''\r\n{value}\r\n'''"), false, "password"),
            (format!("password = \"\"\"\n    {value}\n    \"\"\""), false, "password"),
            (format!("password = '''\n\n{value}\r\n\r\n'''"), false, "password"),
            (format!("password = \"\"\"\\\n\n    {value}\\ \r\n    \"\"\""), false, "password"),
            (format!("password = \"\"\"\\\n    \\ \t\r\n    {value}\\\r\n    \\ \t\n    \"\"\""), false, "password"),
            (format!("password = \"\"\"{}\\\n    {}\\ \r\n    {}\"\"\"", &value[..13], &value[13..26], &value[26..]), false, "password"),
        ];
        for (line, bare, name) in &cases {
            let found = scan(line.as_bytes(), *bare);
            assert_eq!(found.len(), 1, "{line}: {found:?}");
            assert!(found[0].what.contains(name), "{line}: {found:?}");
            assert!(!found[0].what.contains(value.as_str()) && !found[0].what.contains(hex.as_str()), "{found:?}");
        }
        // In Rust, TOML and JSON a value is a string literal.
        assert_eq!(scan(format!("let token = {value};").as_bytes(), false), []);
        // A value on the next line counts only as a string literal.
        assert_eq!(scan(format!("TOKEN=\n{value}").as_bytes(), true), []);
    }

    #[test]
    fn counts_the_bytes_of_repeated_assignments_once() {
        let names = "password=".repeat(2000);
        // Only the last name's value looks random: the values before it hold `=` and one case.
        let value = random(40, 45, LOWER_DIGITS);
        for (text, findings) in [(names.clone(), 0), (format!("{names}{value}\ntoken={value}\n"), 2), (format!("{names}{value}.json"), 0)] {
            let mut run = BareRun::default();
            let found = scan_with(text.as_bytes(), true, &mut run);
            assert_eq!(found.len(), findings, "{found:?}");
            // Each byte is added to the counts once and taken off them once at most.
            assert!(run.counted <= 2 * text.len(), "counted {} bytes of a text of {}", run.counted, text.len());
        }
    }

    #[test]
    fn checks_the_files_git_tracks_or_would_add() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let dir = std::env::temp_dir().join(format!("xtask-secrets-{}-{nanos}", std::process::id()));
        let _cleanup = TempDir(dir.clone());
        let repo = dir.join("repo");
        std::fs::create_dir_all(repo.join("nested")).unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            let mut c = std::process::Command::new("git");
            c.env_remove("GIT_DIR").env_remove("GIT_WORK_TREE").env_remove("GIT_INDEX_FILE").env_remove("GIT_CONFIG");
            // No hook runs, including one a global `core.hooksPath` names.
            let no_hooks = format!("core.hooksPath={}", dir.join("no-hooks").display());
            let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"];
            c.args(["-c", &no_hooks]).args(identity).args(args).current_dir(cwd);
            let out = c.output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git(&repo, &["init", "--quiet", "--template="]);
        // Only the ignore rules the test writes, not the caller's global ones.
        std::fs::write(dir.join("no-excludes"), "").unwrap();
        git(&repo, &["config", "--local", "core.excludesFile", &dir.join("no-excludes").to_string_lossy()]);
        let token = format!("{}{}", ["gh", "p_"].concat(), random(36, 40, BASE62));
        let utf16 = |big_endian: bool| -> Vec<u8> {
            let units = std::iter::once(0xFEFF).chain(format!("note\n{token}\n").encode_utf16().collect::<Vec<_>>());
            units.flat_map(|u: u16| if big_endian { u.to_be_bytes() } else { u.to_le_bytes() }).collect()
        };
        std::fs::write(repo.join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(repo.join("tracked.txt"), format!("one\n{token}\n")).unwrap();
        std::fs::write(repo.join("deleted.txt"), "two\n").unwrap();
        std::fs::write(repo.join("skipped.txt"), "three\n").unwrap();
        std::fs::write(repo.join("gone.txt"), "four\n").unwrap();
        git(&repo, &["add", ".gitignore", "tracked.txt", "deleted.txt", "skipped.txt", "gone.txt"]);
        std::fs::remove_file(repo.join("deleted.txt")).unwrap();
        // A file a sparse checkout leaves off the disk.
        git(&repo, &["update-index", "--skip-worktree", "skipped.txt"]);
        std::fs::remove_file(repo.join("skipped.txt")).unwrap();
        // A tracked file that is now an empty folder.
        std::fs::remove_file(repo.join("gone.txt")).unwrap();
        std::fs::create_dir(repo.join("gone.txt")).unwrap();
        std::fs::write(repo.join("untracked.txt"), format!("{token}\n")).unwrap();
        std::fs::write(repo.join("ignored.txt"), format!("{token}\n")).unwrap();
        std::fs::write(repo.join("image.bin"), [b"\x89PNG\0\0".as_slice(), token.as_bytes()].concat()).unwrap();
        std::fs::write(repo.join("utf16le.txt"), utf16(false)).unwrap();
        std::fs::write(repo.join("utf16be.txt"), utf16(true)).unwrap();
        std::fs::write(repo.join("large.txt"), "x".repeat(101)).unwrap();
        // A nested repository, which `git add` would stage as a submodule.
        git(&repo.join("nested"), &["init", "--quiet", "--template="]);
        std::fs::write(repo.join("nested/inner.txt"), format!("{token}\n")).unwrap();
        git(&repo.join("nested"), &["add", "inner.txt"]);
        git(&repo.join("nested"), &["commit", "--quiet", "-m", "t"]);
        // A symbolic link to a file outside the repository holds a path without a token.
        std::fs::write(dir.join("outside.txt"), format!("{token}\n")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("outside.txt"), repo.join("link.txt")).unwrap();
        // A tracked file whose folder is now a symbolic link to a folder outside the repository.
        #[cfg(unix)]
        {
            std::fs::create_dir_all(repo.join("away")).unwrap();
            std::fs::write(repo.join("away/inner.txt"), "five\n").unwrap();
            git(&repo, &["add", "away/inner.txt"]);
            std::fs::remove_dir_all(repo.join("away")).unwrap();
            std::fs::create_dir_all(dir.join("elsewhere")).unwrap();
            std::fs::write(dir.join("elsewhere/inner.txt"), format!("{token}\n")).unwrap();
            std::os::unix::fs::symlink(dir.join("elsewhere"), repo.join("away")).unwrap();
            // The same, with the file missing from the folder outside.
            std::fs::create_dir_all(repo.join("absent")).unwrap();
            std::fs::write(repo.join("absent/inner.txt"), "six\n").unwrap();
            git(&repo, &["add", "absent/inner.txt"]);
            std::fs::remove_dir_all(repo.join("absent")).unwrap();
            std::fs::create_dir_all(dir.join("empty")).unwrap();
            std::os::unix::fs::symlink(dir.join("empty"), repo.join("absent")).unwrap();
        }
        // A tracked file whose folder was deleted.
        std::fs::create_dir_all(repo.join("removed")).unwrap();
        std::fs::write(repo.join("removed/inner.txt"), "seven\n").unwrap();
        git(&repo, &["add", "removed/inner.txt"]);
        std::fs::remove_dir_all(repo.join("removed")).unwrap();
        let (_, problems) = layers::git_files(&repo, &[]).and_then(|files| check_files(&repo, &files, 100)).unwrap();
        let mut places: Vec<&str> = problems.iter().filter_map(|p| p.split_once(": ").map(|(place, _)| place)).collect();
        places.sort_unstable();
        let mut expected =
            vec!["gone.txt", "image.bin:1", "large.txt", "skipped.txt", "tracked.txt:2", "untracked.txt:1", "utf16be.txt:2", "utf16le.txt:2"];
        if cfg!(unix) {
            expected.splice(0..0, ["absent/inner.txt", "away/inner.txt"]);
        }
        assert_eq!(places, expected, "{problems:?}");
    }

    #[test]
    fn reads_utf16_from_an_odd_offset() {
        let token = format!("{}{}", ["gh", "p_"].concat(), random(36, 41, BASE62));
        for big_endian in [false, true] {
            let units = format!("{token}\n").encode_utf16().collect::<Vec<_>>();
            let text: Vec<u8> =
                std::iter::once(7).chain(units.into_iter().flat_map(|u| if big_endian { u.to_be_bytes() } else { u.to_le_bytes() })).collect();
            let found = file_findings(&text, false, &mut Vec::new());
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(found[0].what.contains("ghp_"), "{found:?}");
        }
    }

    #[test]
    fn reports_each_utf16_token_on_a_line_once() {
        let tokens = [46, 47].map(|seed| format!("{}{}", ["gh", "p_"].concat(), random(36, seed, BASE62)));
        // Read one byte off, the line break between two characters outside ASCII is lost.
        let line = format!("\u{FEFF}one \u{4E00}\n\u{4E00} {} {}\n", tokens[0], tokens[1]);
        for big_endian in [false, true] {
            let text: Vec<u8> = line.encode_utf16().flat_map(|u| if big_endian { u.to_be_bytes() } else { u.to_le_bytes() }).collect();
            let found = file_findings(&text, false, &mut Vec::new());
            assert_eq!(found.iter().map(|f| f.line).collect::<Vec<_>>(), [2, 2], "{found:?}");
        }
    }

    #[test]
    fn stops_at_the_most_problems_it_lists() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let dir = std::env::temp_dir().join(format!("xtask-secrets-many-{}-{nanos}", std::process::id()));
        let _cleanup = TempDir(dir.clone());
        std::fs::create_dir_all(&dir).unwrap();
        let line = format!("{}{}\n", ["gh", "p_"].concat(), random(36, 48, BASE62));
        let files = ["a.txt", "b.txt", "c.txt"].map(|path| {
            std::fs::write(dir.join(path), line.repeat(MAX_PROBLEMS - 1)).unwrap();
            GitFile { path: path.to_owned(), link: false, tracked: true, sparse: false, submodule: false }
        });
        let (read, problems) = check_files(&dir, &files, MAX_FILE_BYTES).unwrap();
        assert_eq!((read, problems.len()), (2, MAX_PROBLEMS));
        // One file's list is cut as it is built.
        assert_eq!(scan(line.repeat(MAX_PROBLEMS + 1).as_bytes(), false).len(), MAX_PROBLEMS);
    }
}
