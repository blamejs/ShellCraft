//! `cargo xtask formats`: the registry of the formats ShellCraft writes, `FORMATS` in
//! `shellcraft-formats`, and the fixtures of each format version (AGENTS.md › Save formats).
//!
//! - Each row has a name made of lowercase ASCII letters and digits in groups joined by single
//!   dashes, with a last group that is not all digits, a version of 1 or more, an owner that is a
//!   `shellcraft-<name>` workspace member, and a marker that follows its rules: a tag prefix is
//!   `shellcraft-<name>-`, a key is a bare TOML key, magic bytes are not empty, and a version
//!   table's name is ASCII letters, digits and underscores and does not start with a digit. No
//!   two rows share a name, and no row's magic bytes start with another row's.
//! - The owner of each format holds `tests/fixtures/<name>/v<N>/` with a file in it for every
//!   version from 1 to the current one, and `tests/fixtures/<name>/` holds nothing else except
//!   names that start with a dot.
//! - No other crate holds a `tests/fixtures/<name>/v<N>/` folder for a format without a row or for
//!   another crate's format.
//! - No string literal in a `.rs` file holds a format tag (`shellcraft-`, a format name and a dash,
//!   then a version or nothing), except tags of the registry's rows, with a version from 1 to the
//!   row's current one or none, in `shellcraft-formats` itself. A literal that starts on a line
//!   with a `// format-tag-ok` line comment is not read. The scan decodes escapes in cooked literals.
//!
//! `xtask` and the `craft-<name>` crates are left out of the fixture and tag scans. The scans read
//! the folder of each member and the folders below it, except other packages' folders (those with
//! a `Cargo.toml`), Cargo's output folders, symbolic links and names that start with a dot.

use std::path::{Path, PathBuf};

use craft_xtask::runner::StepLog;
use shellcraft_formats::{FORMATS, Format, Marker};

use crate::{layers, workspace};

/// The package that holds the registry.
pub const REGISTRY_CRATE: &str = "shellcraft-formats";

/// The tooling package, which the scans leave out.
const XTASK: &str = "xtask";

/// The start of every format tag.
pub const TAG_START: &str = "shellcraft-";

/// The comment that marks a line whose string literals hold a name shaped like a format tag that is
/// not one, such as a thread name or a file name prefix.
pub const ALLOW: &str = "format-tag-ok";

/// The folder of a crate that holds the fixtures of its formats, one folder per format.
pub const FIXTURES: &str = "tests/fixtures";

/// The largest `.rs` file, in bytes, that the tag scan reads.
pub const MAX_SOURCE_BYTES: u64 = 16 * 1024 * 1024;

/// A workspace member: its package name and the folder of its manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub dir: PathBuf,
}

/// What [`check`] found.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    pub problems: Vec<String>,
    /// The crates whose `.rs` files the tag scan read.
    pub crates: usize,
    /// The `.rs` files the tag scan read.
    pub files: usize,
}

/// Runs every rule over the workspace.
pub fn run(root: &Path, log: &mut StepLog) -> Result<(), String> {
    log.command("cargo xtask formats");
    let metadata = workspace::metadata(root)?;
    let (cargo_root, members) = members(&metadata)?;
    let output_dirs = layers::output_dirs(&metadata)?;
    let report = check(&cargo_root, FORMATS, &members, &output_dirs)?;
    if report.problems.is_empty() {
        println!(
            "formats: {} formats in the registry; {} .rs files in {} crates checked for format tags",
            FORMATS.len(),
            report.files,
            report.crates
        );
        Ok(())
    } else {
        Err(format!("formats: {} problems:\n  {}", report.problems.len(), report.problems.join("\n  ")))
    }
}

/// The workspace root and the members in `cargo metadata --no-deps` output.
pub fn members(metadata: &[u8]) -> Result<(PathBuf, Vec<Member>), String> {
    let value: serde_json::Value = serde_json::from_slice(metadata).map_err(|e| format!("cargo metadata: {e}"))?;
    let root = value.get("workspace_root").and_then(serde_json::Value::as_str).ok_or("cargo metadata: no `workspace_root`")?;
    let packages = value.get("packages").and_then(serde_json::Value::as_array).ok_or("cargo metadata: no `packages` list")?;
    let members = packages
        .iter()
        .map(|p| {
            let name = p.get("name").and_then(serde_json::Value::as_str).ok_or("cargo metadata: a package has no name")?;
            let manifest =
                p.get("manifest_path").and_then(serde_json::Value::as_str).ok_or_else(|| format!("cargo metadata: `{name}` has no manifest path"))?;
            let dir = Path::new(manifest).parent().ok_or_else(|| format!("cargo metadata: the manifest {manifest} of `{name}` has no folder"))?;
            Ok(Member { name: name.to_owned(), dir: dir.to_path_buf() })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok((PathBuf::from(root), members))
}

/// Every rule, with `formats` as the registry, over `members` of the workspace at `root`, where
/// `output_dirs` are Cargo's output folders. Paths in the problems are relative to `root` when they
/// are inside it.
pub fn check(root: &Path, formats: &[Format], members: &[Member], output_dirs: &[PathBuf]) -> Result<Report, String> {
    let output_dirs = &with_resolved(output_dirs);
    let names: Vec<&str> = members.iter().map(|m| m.name.as_str()).collect();
    let mut report = Report { problems: registry_problems(formats, &names), ..Report::default() };
    // A row whose name or version breaks the rules, or that repeats a name, has no fixtures to check.
    for (i, format) in formats.iter().enumerate() {
        let repeated = formats.get(..i).unwrap_or_default().iter().any(|f| f.name == format.name);
        if repeated || !is_name(format.name) || format.current == 0 {
            continue;
        }
        if let Some(owner) = members.iter().find(|m| m.name == format.owner) {
            report.problems.extend(fixture_problems(root, format, &owner.dir, output_dirs)?);
        }
    }
    for member in members.iter().filter(|m| m.name != XTASK && !is_craft_crate(&m.name)) {
        report.problems.extend(stray_fixture_problems(root, member, formats, output_dirs)?);
        let files = source_files(&member.dir, output_dirs)?;
        report.crates += 1;
        report.files += files.len();
        let registry = member.name == REGISTRY_CRATE;
        for file in &files {
            report.problems.extend(tag_problems(root, file, formats, registry, MAX_SOURCE_BYTES)?);
        }
    }
    Ok(report)
}

/// The rules for the rows of the registry `formats`, where `members` are the package names of the
/// workspace members.
pub fn registry_problems(formats: &[Format], members: &[&str]) -> Vec<String> {
    let mut problems = Vec::new();
    for (i, format) in formats.iter().enumerate() {
        let name = format.name;
        let earlier = formats.get(..i).unwrap_or_default();
        if !is_name(name) {
            problems.push(format!(
                "`{name}`: a format name is lowercase ASCII letters and digits in groups joined by single dashes, and its last group is not all digits"
            ));
        }
        if earlier.iter().any(|f| f.name == name) {
            problems.push(format!("`{name}` has more than one row"));
        }
        if format.current == 0 {
            problems.push(format!("`{name}`: its version is 0; versions start at 1"));
        }
        if !members.contains(&format.owner) {
            problems.push(format!("`{name}`: its owner `{}` is not a workspace member", format.owner));
        } else if !format.owner.starts_with(TAG_START) {
            problems.push(format!("`{name}`: its owner `{}` is not a `shellcraft-<name>` crate", format.owner));
        }
        match format.marker {
            Marker::Tag(prefix) => {
                let want = format!("{TAG_START}{name}-");
                if prefix != want {
                    problems.push(format!("`{name}`: its tag prefix is `{prefix}`; the prefix of the format `{name}` is `{want}`"));
                }
            }
            Marker::Key(key) => {
                if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
                    problems.push(format!("`{name}`: its key `{key}` is not a bare TOML key"));
                }
            }
            Marker::Magic(magic) => {
                if magic.is_empty() {
                    problems.push(format!("`{name}`: its magic bytes are empty"));
                }
                for other in earlier {
                    if let Marker::Magic(theirs) = other.marker
                        && !magic.is_empty()
                        && !theirs.is_empty()
                        && (magic.starts_with(theirs) || theirs.starts_with(magic))
                    {
                        problems.push(format!("`{name}` and `{}`: the magic bytes of one start with the magic bytes of the other", other.name));
                    }
                }
            }
            Marker::UserVersion => {}
            Marker::VersionTable(table) => {
                let named = table.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
                if !named || !table.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                    problems.push(format!(
                        "`{name}`: its version table `{table}` is not ASCII letters, digits and underscores after a letter or underscore"
                    ));
                }
            }
        }
    }
    problems
}

/// The fixture rules for `format`, whose owner's folder is `owner_dir`: its `tests/fixtures/<name>/`
/// holds a `v<N>/` folder with a file in it for each version from 1 to the current one, and nothing
/// else except names that start with a dot. Required folders and files count only outside the
/// folders of other packages and the folders in `output_dirs`, Cargo's output folders.
fn fixture_problems(root: &Path, format: &Format, owner_dir: &Path, output_dirs: &[PathBuf]) -> Result<Vec<String>, String> {
    let (name, current) = (format.name, format.current);
    let dir = owner_dir.join(FIXTURES).join(name);
    let rule = format!("each version from 1 to {current} has a folder there");
    for path in [&owner_dir.join("tests"), &owner_dir.join(FIXTURES), &dir] {
        match kind(path)? {
            Kind::Folder if !is_scanned(path, output_dirs)? => {
                return Ok(vec![format!("`{name}`: {} is inside another package or Cargo's output folders; {rule}", shown(root, path))]);
            }
            Kind::Folder => {}
            Kind::Missing => return Ok(vec![format!("`{name}`: {} is missing; {rule}", shown(root, &dir))]),
            Kind::File | Kind::Link | Kind::Other => return Ok(vec![format!("`{name}`: {} is not a folder; {rule}", shown(root, path))]),
        }
    }
    let mut problems = Vec::new();
    let mut present = Vec::new();
    for (entry, path) in entries(&dir)? {
        if entry.starts_with('.') {
            continue;
        }
        match (version_folder(&entry), kind(&path)?) {
            (Some(n), Kind::Folder) if n <= current && !is_scanned(&path, output_dirs)? => {
                problems.push(format!("`{name}`: {} is inside another package or Cargo's output folders; {rule}", shown(root, &path)));
            }
            (Some(n), Kind::Folder) if n <= current => {
                present.push(n);
                if !holds_file(&path, output_dirs)? {
                    problems.push(format!("`{name}`: {} holds no file", shown(root, &path)));
                }
            }
            (Some(_), Kind::Folder) => problems.push(format!("`{name}`: {} is past the current version {current}", shown(root, &path))),
            _ => problems.push(format!("`{name}`: {} is not a version folder (v1 to v{current})", shown(root, &path))),
        }
    }
    present.sort_unstable();
    // The versions from 1 to the current one without a folder, as ranges.
    let mut next = 1u64;
    for n in present.iter().map(|&n| u64::from(n)).chain([u64::from(current) + 1]) {
        if n > next {
            let missing = if n - 1 == next { format!("v{next} folder") } else { format!("folders v{next} to v{}", n - 1) };
            problems.push(format!("`{name}`: {} has no {missing}; {rule}", shown(root, &dir)));
        }
        next = next.max(n + 1);
    }
    Ok(problems)
}

/// The folders `tests/fixtures/<name>/` of `member` that hold a `v<N>/` folder, where `<name>` is
/// not a format that `member` owns. The scan skips folders of other packages and Cargo's output
/// folders in `output_dirs`.
fn stray_fixture_problems(root: &Path, member: &Member, formats: &[Format], output_dirs: &[PathBuf]) -> Result<Vec<String>, String> {
    let dir = member.dir.join(FIXTURES);
    for path in [&member.dir.join("tests"), &dir] {
        if kind(path)? != Kind::Folder || !is_scanned(path, output_dirs)? {
            return Ok(Vec::new());
        }
    }
    let mut problems = Vec::new();
    for (name, path) in entries(&dir)? {
        if name.starts_with('.')
            || kind(&path)? != Kind::Folder
            || !is_scanned(&path, output_dirs)?
            || formats.iter().any(|f| f.name == name && f.owner == member.name)
        {
            continue;
        }
        let mut versions = false;
        for (entry, inner) in entries(&path)? {
            if is_version_name(&entry) && kind(&inner)? == Kind::Folder && is_scanned(&inner, output_dirs)? {
                versions = true;
                break;
            }
        }
        if !versions {
            continue;
        }
        match formats.iter().find(|f| f.name == name) {
            Some(f) => problems.push(format!("`{}`: {} holds fixtures of `{name}`, which belongs to `{}`", member.name, shown(root, &path), f.owner)),
            None => problems.push(format!(
                "`{}`: {} holds fixtures of `{name}`, which has no row in the {REGISTRY_CRATE} registry",
                member.name,
                shown(root, &path)
            )),
        }
    }
    Ok(problems)
}

/// The format tags in the string literal values of the `.rs` file `file`. Outside the registry crate
/// (`registry` false) every tag is a problem; inside it, a tag whose prefix is not a row's or whose
/// version is not from 1 to the row's current one. A literal that starts on a line with a line
/// comment holding [`ALLOW`] is not read.
fn tag_problems(root: &Path, file: &Path, formats: &[Format], registry: bool, max_bytes: u64) -> Result<Vec<String>, String> {
    let size = std::fs::metadata(file).map_err(|e| format!("read {}: {e}", file.display()))?.len();
    if size > max_bytes {
        return Ok(vec![format!("{}: {size} bytes, more than the {max_bytes} bytes the format tag scan reads", shown(root, file))]);
    }
    let bytes = std::fs::read(file).map_err(|e| format!("read {}: {e}", file.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    let (literals, allowed) = scan(&text);
    let mut problems = Vec::new();
    for Literal { line, text, raw } in literals {
        if allowed.contains(&line) {
            continue;
        }
        let decoded = if !raw && text.contains('\\') { decode_cooked(text) } else { None };
        for tag in tags(decoded.as_deref().unwrap_or(text)) {
            let prefix = tag.trim_end_matches(|c: char| c.is_ascii_digit());
            let version = tag.get(prefix.len()..).unwrap_or_default();
            let row = formats.iter().find(|f| matches!(f.marker, Marker::Tag(p) if p == prefix));
            let at = format!("{}:{line}", shown(root, file));
            match row {
                Some(f) if registry => {
                    if !version.is_empty() && !version.parse::<u32>().is_ok_and(|n| (1..=f.current).contains(&n)) {
                        problems.push(format!("{at} holds the format tag `{tag}`; the versions of `{}` are 1 to {}", f.name, f.current));
                    }
                }
                Some(f) => {
                    problems.push(format!("{at} holds the format tag `{tag}`; code takes the tag of `{}` from the {REGISTRY_CRATE} registry", f.name))
                }
                None => problems.push(format!("{at} holds the format tag `{tag}`, and the {REGISTRY_CRATE} registry has no row with that tag")),
            }
        }
    }
    Ok(problems)
}

/// The string literals in the Rust source `text`, with the line each one starts on, from 1, and its
/// text between the quotes as written, escapes included. Comments, character literals and
/// lifetimes are skipped. An unclosed literal runs to the end of `text`.
#[cfg(test)]
fn string_literals(text: &str) -> Vec<(usize, &str)> {
    scan(text).0.into_iter().map(|literal| (literal.line, literal.text)).collect()
}

/// A string literal's starting line, text as written between the quotes, and whether it is raw.
struct Literal<'a> {
    line: usize,
    text: &'a str,
    raw: bool,
}

/// The string literals in the Rust source `text` and the lines that hold a line comment with
/// [`ALLOW`] in it as a whole word. Lines start at 1. The scan skips a byte order mark and a shebang
/// line at the start, comments, character literals, lifetimes and whitespace. An unclosed literal
/// runs to the end of `text`.
fn scan(text: &str) -> (Vec<Literal<'_>>, Vec<usize>) {
    let b = text.as_bytes();
    let at = |i: usize| b.get(i).copied();
    let mut out = Vec::new();
    let mut allowed = Vec::new();
    let mut line = 1;
    let mut i = shebang_end(text);
    while let Some(c) = at(i) {
        match c {
            b'\n' => {
                line += 1;
                i += 1;
            }
            b'/' if at(i + 1) == Some(b'/') => {
                let start = i;
                while at(i).is_some_and(|c| c != b'\n') {
                    i += 1;
                }
                if text.get(start..i).is_some_and(marks_allowed) {
                    allowed.push(line);
                }
            }
            c if !c.is_ascii() && unicode_space_len(b, i) > 0 => i += unicode_space_len(b, i),
            b'/' if at(i + 1) == Some(b'*') => {
                let mut depth = 0usize;
                while let Some(c) = at(i) {
                    match (c, at(i + 1)) {
                        (b'/', Some(b'*')) => {
                            depth += 1;
                            i += 2;
                        }
                        (b'*', Some(b'/')) => {
                            depth = depth.saturating_sub(1);
                            i += 2;
                            if depth == 0 {
                                break;
                            }
                        }
                        (b'\n', _) => {
                            line += 1;
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
            }
            b'"' => {
                let (end, lines) = quoted_end(b, i + 1);
                out.push(Literal { line, text: text.get(i + 1..end).unwrap_or_default(), raw: false });
                line += lines;
                i = after_suffix(b, end + 1);
            }
            b'\'' => i = after_quote(b, i),
            c if c == b'_' || c.is_ascii_alphabetic() || !c.is_ascii() => {
                let start = i;
                while at(i).is_some_and(|c| c == b'_' || c.is_ascii_alphanumeric() || !c.is_ascii()) && unicode_space_len(b, i) == 0 {
                    i += 1;
                }
                match (b.get(start..i).unwrap_or_default(), at(i)) {
                    (b"b" | b"c", Some(b'"')) => {
                        let (end, lines) = quoted_end(b, i + 1);
                        out.push(Literal { line, text: text.get(i + 1..end).unwrap_or_default(), raw: false });
                        line += lines;
                        i = after_suffix(b, end + 1);
                    }
                    (b"r" | b"br" | b"cr", Some(b'"' | b'#')) => {
                        let hashes = b.get(i..).unwrap_or_default().iter().take_while(|&&c| c == b'#').count();
                        // Otherwise a raw identifier such as `r#type`, read as the identifier after the `#`.
                        if at(i + hashes) == Some(b'"') {
                            let start = i + hashes + 1;
                            let (end, lines) = raw_end(b, start, hashes);
                            out.push(Literal { line, text: text.get(start..end).unwrap_or_default(), raw: true });
                            line += lines;
                            i = after_suffix(b, end + 1 + hashes);
                        }
                    }
                    _ => {}
                }
            }
            _ => i += 1,
        }
    }
    (out, allowed)
}

/// Where the Rust compiler starts reading the source `text`: after a byte order mark, and after a
/// shebang line (`#!` at the start that is not followed, past whitespace and comments, by the `[` of
/// an inner attribute), at the line break that ends it (<https://doc.rust-lang.org/reference/input-format.html>).
fn shebang_end(text: &str) -> usize {
    let bom = if text.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
    let rest = text.get(bom..).unwrap_or_default();
    match rest.strip_prefix("#!") {
        Some(after) if !after_trivia(after).starts_with('[') => bom + rest.find('\n').unwrap_or(rest.len()),
        _ => bom,
    }
}

/// `text` after the whitespace and the comments at its start. Doc comments (`///`, `//!`, `/**`,
/// `/*!`) are tokens and end the skip, as in the compiler's shebang rule.
fn after_trivia(mut text: &str) -> &str {
    loop {
        text = text.trim_start_matches(is_rust_whitespace);
        let doc = (text.starts_with("///") && !text.starts_with("////"))
            || text.starts_with("//!")
            || (text.starts_with("/**") && !text.starts_with("/***") && !text.starts_with("/**/"))
            || text.starts_with("/*!");
        if doc {
            return text;
        }
        if text.starts_with("//") {
            text = text.find('\n').map_or("", |n| text.get(n..).unwrap_or_default());
        } else if text.starts_with("/*") {
            let b = text.as_bytes();
            let (mut i, mut depth) = (0, 0usize);
            while i < b.len() {
                match (b.get(i), b.get(i + 1)) {
                    (Some(b'/'), Some(b'*')) => {
                        depth += 1;
                        i += 2;
                    }
                    (Some(b'*'), Some(b'/')) => {
                        depth = depth.saturating_sub(1);
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => i += 1,
                }
            }
            text = text.get(i.min(b.len())..).unwrap_or_default();
        } else {
            return text;
        }
    }
}

/// Whether `c` is whitespace in Rust source (`Pattern_White_Space`,
/// <https://doc.rust-lang.org/reference/whitespace.html>).
fn is_rust_whitespace(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{85}' | '\u{200e}' | '\u{200f}' | '\u{2028}' | '\u{2029}')
}

/// The length in bytes of the non-ASCII Rust whitespace character at `i` in `b` (U+0085, U+200E,
/// U+200F, U+2028 or U+2029), or 0 when another byte is there.
fn unicode_space_len(b: &[u8], i: usize) -> usize {
    match b.get(i..).unwrap_or_default() {
        [0xC2, 0x85, ..] => 2,
        [0xE2, 0x80, 0x8E | 0x8F | 0xA8 | 0xA9, ..] => 3,
        _ => 0,
    }
}

/// Whether the line comment `comment` holds [`ALLOW`] as a whole word: not joined to a letter, a
/// digit, `-` or `_` on either side.
fn marks_allowed(comment: &str) -> bool {
    let joins = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '-' || c == '_');
    comment.match_indices(ALLOW).any(|(at, _)| {
        let before = comment.get(..at).and_then(|s| s.chars().next_back());
        let after = comment.get(at + ALLOW.len()..).and_then(|s| s.chars().next());
        !joins(before) && !joins(after)
    })
}

/// The value of a cooked string literal, or `None` if an escape cannot be decoded.
fn decode_cooked(text: &str) -> Option<String> {
    let mut value = String::with_capacity(text.len());
    let mut remaining = text;
    while let Some((before, escaped)) = remaining.split_once('\\') {
        value.push_str(before);
        let (escape, rest) = escaped.split_at_checked(1)?;
        remaining = rest;
        let c = match escape {
            "n" => '\n',
            "r" => '\r',
            "t" => '\t',
            "\\" => '\\',
            "0" => '\0',
            "'" => '\'',
            "\"" => '"',
            "x" => {
                let (digits, after) = rest.split_at_checked(2)?;
                if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return None;
                }
                remaining = after;
                char::from(u8::from_str_radix(digits, 16).ok()?)
            }
            "u" => {
                let (digits, after) = rest.strip_prefix('{')?.split_once('}')?;
                remaining = after;
                unicode_escape(digits)?
            }
            "\n" | "\r" if escaped.starts_with('\n') || rest.starts_with('\n') => {
                remaining = rest.trim_start_matches([' ', '\t', '\n', '\r']);
                continue;
            }
            _ => return None,
        };
        value.push(c);
    }
    value.push_str(remaining);
    Some(value)
}

/// The Unicode scalar written as one to six hexadecimal digits, with underscores after digits.
fn unicode_escape(digits: &str) -> Option<char> {
    if digits.is_empty() || digits.starts_with('_') {
        return None;
    }
    let mut scalar = 0;
    for (i, digit) in digits.chars().filter(|&c| c != '_').enumerate() {
        if i >= 6 {
            return None;
        }
        scalar = scalar * 16 + digit.to_digit(16)?;
    }
    char::from_u32(scalar)
}

/// The end of a string literal whose text starts at `start`, after its opening quote: the index of
/// its closing quote, or the length of `b` when it has none, and the line breaks inside it.
fn quoted_end(b: &[u8], start: usize) -> (usize, usize) {
    let mut lines = 0;
    let mut i = start;
    while let Some(&c) = b.get(i) {
        match c {
            b'"' => return (i, lines),
            b'\\' => {
                // An escaped line break continues the literal on the next line.
                if b.get(i + 1) == Some(&b'\n') {
                    lines += 1;
                }
                i += 2;
            }
            b'\n' => {
                lines += 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    (b.len(), lines)
}

/// The end of a raw string literal with `hashes` `#` signs whose text starts at `start`: the index of
/// its closing quote, or the length of `b` when it has none, and the line breaks inside it.
fn raw_end(b: &[u8], start: usize, hashes: usize) -> (usize, usize) {
    let mut lines = 0;
    let mut i = start;
    while let Some(&c) = b.get(i) {
        if c == b'"' && b.get(i + 1..i + 1 + hashes).is_some_and(|after| after.iter().all(|&x| x == b'#')) {
            return (i, lines);
        }
        if c == b'\n' {
            lines += 1;
        }
        i += 1;
    }
    (b.len(), lines)
}

/// Where reading goes on after a string or character literal that ends before `i`: past the suffix
/// that follows its closing quote, if any. The compiler reads `"x"r` as one literal with the suffix
/// `r`, so a quote after the suffix opens a cooked literal, not a raw one
/// (<https://doc.rust-lang.org/reference/tokens.html#suffixes>).
fn after_suffix(b: &[u8], mut i: usize) -> usize {
    while b.get(i).is_some_and(|&c| c == b'_' || c.is_ascii_alphanumeric() || !c.is_ascii()) && unicode_space_len(b, i) == 0 {
        i += 1;
    }
    i
}

/// Where reading goes on after the `'` at `i`: past the character literal it opens (`'x'`, `'\n'`,
/// `'\u{1F600}'`) and its suffix, or past the quote alone when it starts a lifetime or a label.
fn after_quote(b: &[u8], i: usize) -> usize {
    match b.get(i + 1) {
        Some(b'\\') => {
            // The escaped character, then up to the closing quote on the same line.
            let mut j = i + 2 + b.get(i + 2).map_or(1, |&c| utf8_len(c));
            while let Some(&c) = b.get(j) {
                match c {
                    b'\'' => return after_suffix(b, j + 1),
                    b'\n' => break,
                    _ => j += 1,
                }
            }
            i + 1
        }
        Some(&c) if c != b'\'' && c != b'\n' && b.get(i + 1 + utf8_len(c)) == Some(&b'\'') => after_suffix(b, i + 2 + utf8_len(c)),
        _ => i + 1,
    }
}

/// The length in bytes of the UTF-8 character that starts with the byte `lead`.
fn utf8_len(lead: u8) -> usize {
    match lead {
        0xF0..=0xF7 => 4,
        0xE0..=0xEF => 3,
        0xC0..=0xDF => 2,
        _ => 1,
    }
}

/// The format tags in `text`: each run of lowercase ASCII letters, digits and dashes that starts with
/// `shellcraft-`, follows no such character, and is `shellcraft-`, a format name and a dash, then a
/// version or nothing.
pub fn tags(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(start) = text.get(from..).and_then(|rest| rest.find(TAG_START)).map(|at| from + at) {
        let end = text.get(start..).and_then(|rest| rest.find(|c: char| !is_tag_char(c))).map_or(text.len(), |n| start + n);
        let joined = text.get(..start).and_then(|before| before.chars().next_back()).is_some_and(is_tag_char);
        if let Some(token) = text.get(start..end)
            && !joined
            && tag_name(token).is_some()
        {
            out.push(token);
        }
        from = end;
    }
    out
}

fn is_tag_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
}

/// The format name in the tag `token`, `shellcraft-<name>-` followed by a version or nothing.
fn tag_name(token: &str) -> Option<&str> {
    token.strip_prefix(TAG_START)?.trim_end_matches(|c: char| c.is_ascii_digit()).strip_suffix('-').filter(|name| is_name(name))
}

/// Whether `name` is lowercase ASCII letters and digits in groups joined by single dashes, with a
/// last group that is not all digits.
fn is_name(name: &str) -> bool {
    name.split('-').all(|group| !group.is_empty() && group.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
        && name.rsplit('-').next().is_some_and(|last| !last.bytes().all(|b| b.is_ascii_digit()))
}

/// The version of a fixture folder named `v<N>`: `N`, 1 or more, in decimal without a leading zero.
/// A name of that form whose number does not fit a `u32` has none.
fn version_folder(name: &str) -> Option<u32> {
    if !is_version_name(name) {
        return None;
    }
    name.get(1..)?.parse().ok()
}

/// Whether `name` has the form `v<N>`, `N` in decimal without a leading zero, whatever its size.
fn is_version_name(name: &str) -> bool {
    name.strip_prefix('v').is_some_and(|digits| !digits.is_empty() && !digits.starts_with('0') && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn is_craft_crate(name: &str) -> bool {
    name.starts_with("craft-")
}

/// What is at a path, without following a symbolic link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Missing,
    Folder,
    File,
    Link,
    /// A special file, such as a FIFO or a socket.
    Other,
}

fn kind(path: &Path) -> Result<Kind, String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(Kind::Folder),
        Ok(meta) if meta.is_file() => Ok(Kind::File),
        Ok(meta) if meta.is_symlink() => Ok(Kind::Link),
        Ok(_) => Ok(Kind::Other),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Kind::Missing),
        Err(e) => Err(format!("read {}: {e}", path.display())),
    }
}

/// The entries of the folder `dir`, with their names, in the order of their names.
fn entries(dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))? {
        let entry = entry.map_err(|e| format!("read {}: {e}", dir.display()))?;
        out.push((entry.file_name().to_string_lossy().into_owned(), entry.path()));
    }
    out.sort();
    Ok(out)
}

/// Whether the folder `dir`, or a folder below it, holds a file whose name does not start with a
/// dot. The folders of other packages (those with a `Cargo.toml`), the folders in `output_dirs` and
/// symbolic links are not read.
fn holds_file(dir: &Path, output_dirs: &[PathBuf]) -> Result<bool, String> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(folder) = stack.pop() {
        for (name, path) in entries(&folder)? {
            if name.starts_with('.') {
                continue;
            }
            match kind(&path)? {
                Kind::File => return Ok(true),
                Kind::Folder if is_scanned(&path, output_dirs)? => stack.push(path),
                Kind::Folder | Kind::Missing | Kind::Link | Kind::Other => {}
            }
        }
    }
    Ok(false)
}

/// Whether the scans read the folder `dir`: it is not one of `output_dirs`, compared as written and,
/// when its symbolic links can be resolved, as resolved, and holds no `Cargo.toml` file or symbolic
/// link, which would make it the folder of another package. A folder or a special file named
/// `Cargo.toml` does not.
fn is_scanned(dir: &Path, output_dirs: &[PathBuf]) -> Result<bool, String> {
    if output_dirs.iter().any(|d| d == dir) {
        return Ok(false);
    }
    if !output_dirs.is_empty() && std::fs::canonicalize(dir).is_ok_and(|resolved| output_dirs.contains(&resolved)) {
        return Ok(false);
    }
    Ok(!matches!(kind(&dir.join("Cargo.toml"))?, Kind::File | Kind::Link))
}

/// `output_dirs` as written, followed by each one with its symbolic links resolved, so that
/// [`is_scanned`] matches an output folder by either spelling. An output folder that does not exist
/// yet has no resolved form.
fn with_resolved(output_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let resolved = output_dirs.iter().filter_map(|d| std::fs::canonicalize(d).ok());
    output_dirs.iter().cloned().chain(resolved).collect()
}

/// The `.rs` files in `dir` and the folders below it, except the folders of other packages (those
/// with a `Cargo.toml`), the folders in `output_dirs`, symbolic links and names that start with a
/// dot, in the order of their paths.
fn source_files(dir: &Path, output_dirs: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(folder) = stack.pop() {
        for (name, path) in entries(&folder)? {
            if name.starts_with('.') {
                continue;
            }
            match kind(&path)? {
                Kind::Folder if is_scanned(&path, output_dirs)? => stack.push(path),
                Kind::File if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("rs")) => files.push(path),
                _ => {}
            }
        }
    }
    files.sort();
    Ok(files)
}

/// `path` relative to `root` with `/` between its components, or as it is when it is outside `root`.
fn shown(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) => rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"),
        Err(_) => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A row of each marker kind, all owned by `shellcraft-engine`.
    const ROWS: &[Format] = &[
        Format { name: "state", owner: "shellcraft-engine", marker: Marker::Tag("shellcraft-state-"), current: 2 },
        Format { name: "config", owner: "shellcraft-engine", marker: Marker::Key("schema_version"), current: 1 },
        Format { name: "ui-state", owner: "shellcraft-engine", marker: Marker::Magic(b"SCUI"), current: 1 },
        Format { name: "usage", owner: "shellcraft-engine", marker: Marker::UserVersion, current: 3 },
        Format { name: "relay", owner: "shellcraft-engine", marker: Marker::VersionTable("_schema_v2"), current: 1 },
    ];

    const MEMBERS: &[&str] = &["xtask", "shellcraft-formats", "shellcraft-engine", "craft-codec"];

    /// A folder under the system's temporary folder, removed with everything in it when the value
    /// is dropped, also when a test fails.
    struct TempDir(PathBuf);

    impl std::ops::Deref for TempDir {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A new empty folder under the system's temporary folder.
    fn temp_dir(label: &str) -> TempDir {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let dir = TempDir(std::env::temp_dir().join(format!("xtask-formats-{label}-{}-{nanos}", std::process::id())));
        std::fs::create_dir_all(&dir.0).unwrap();
        dir
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn reads_string_literals_and_skips_comments_and_characters() {
        let source = [
            r#"// "in a line comment""#,
            r#"/* "in a block /* nested "x" */ comment" */ let a = "plain \"quoted\" text";"#,
            r#"let b = b"bytes"; let c = c"c string";"#,
            r###"let d = r#"raw "with" quotes"#; let e = br##"raw "# bytes"##;"###,
            r#"let q = '"'; let s = "after a quote"; let esc = '\''; let t = "after an escape";"#,
            r#"fn f<'a>(x: &'a str) -> &'a str { x } let r#type = "after a raw identifier";"#,
            r#"let multi = "one"#,
            r#"two"; let next = "line \"#,
            r#"continued"; let u = 'é'; let v = '\u{1F600}'; let w = "last";"#,
            r#"let open = "unclosed"#,
        ]
        .join("\n");
        assert_eq!(
            string_literals(&source),
            [
                (2, r#"plain \"quoted\" text"#),
                (3, "bytes"),
                (3, "c string"),
                (4, r#"raw "with" quotes"#),
                (4, r##"raw "# bytes"##),
                (5, "after a quote"),
                (5, "after an escape"),
                (6, "after a raw identifier"),
                (7, "one\ntwo"),
                (8, "line \\\ncontinued"),
                (9, "last"),
                (10, "unclosed"),
            ]
        );
    }

    #[test]
    fn skips_a_shebang_line_but_not_an_inner_attribute() {
        let shebang = "#!/usr/bin/env run\"x\nconst TAG: &str = \"shellcraft-state-1\";";
        assert_eq!(string_literals(shebang), [(2, "shellcraft-state-1")]);
        assert_eq!(string_literals(&format!("\u{feff}{shebang}")), [(2, "shellcraft-state-1")]);
        assert_eq!(string_literals("#!\n\"after an empty shebang\""), [(2, "after an empty shebang")]);
        assert_eq!(string_literals("#![allow(dead_code)] const A: &str = \"one\";"), [(1, "one")]);
        assert_eq!(string_literals("#! /* a\n */ // b\n [allow(x)] const A: &str = \"two\";"), [(3, "two")]);
        assert_eq!(string_literals("#! /** doc */ [x] \"three\""), Vec::<(usize, &str)>::new(), "a doc comment ends the skip");
    }

    #[test]
    fn unicode_whitespace_separates_tokens() {
        for space in ["\u{85}", "\u{200e}", "\u{200f}", "\u{2028}", "\u{2029}"] {
            let source = format!("let _ = {space}r#\"x \" shellcraft-state-1\"#;");
            assert_eq!(string_literals(&source), [(1, "x \" shellcraft-state-1")], "{space:?}");
            let source = format!("let x{space}r#\"y \" z\"#;");
            assert_eq!(string_literals(&source), [(1, "y \" z")], "{space:?}");
        }
    }

    #[test]
    fn the_allow_marker_is_a_whole_word() {
        let dir = temp_dir("allow-word");
        let file = dir.join("src/lib.rs");
        let source = [
            r#"let _ = "shellcraft-state-1"; // format-tag-ok"#,
            r#"let _ = "shellcraft-state-1"; //format-tag-ok: a thread name"#,
            r#"let _ = "shellcraft-state-1"; // format-tag-okay"#,
            r#"let _ = "shellcraft-state-1"; // not-format-tag-ok"#,
            r#"let _ = "shellcraft-state-1"; // format-tag-ok_x"#,
        ]
        .join("\n");
        write(&file, &source);
        let problems = tag_problems(&dir, &file, &[], false, MAX_SOURCE_BYTES).unwrap();
        let lines: Vec<_> = problems.iter().map(|p| p.split(' ').next().unwrap()).collect();
        assert_eq!(lines, ["src/lib.rs:3", "src/lib.rs:4", "src/lib.rs:5"]);
    }

    #[test]
    fn finds_format_tags() {
        let cases: &[(&str, &[&str])] = &[
            ("shellcraft-state-2", &["shellcraft-state-2"]),
            ("shellcraft-state-", &["shellcraft-state-"]),
            ("shellcraft-memory-entry-1", &["shellcraft-memory-entry-1"]),
            (r#"{"format":"shellcraft-state-1"}"#, &["shellcraft-state-1"]),
            (r#"{\"format\":\"shellcraft-state-1\"}"#, &["shellcraft-state-1"]),
            ("shellcraft-a-1 and shellcraft-b-", &["shellcraft-a-1", "shellcraft-b-"]),
            ("shellcraft-ui-egui", &[]),
            ("shellcraft-proto", &[]),
            ("shellcraft-", &[]),
            ("shellcraft--1", &[]),
            ("shellcraft-state-1x", &[]),
            ("shellcraft-state-1-", &[]),
            ("xshellcraft-state-1", &[]),
            ("a-shellcraft-state-1", &[]),
        ];
        for &(text, expected) in cases {
            assert_eq!(tags(text), expected, "{text}");
        }
    }

    #[test]
    fn checks_the_registry_rows() {
        assert_eq!(registry_problems(ROWS, MEMBERS), Vec::<String>::new());
        assert_eq!(registry_problems(&[], MEMBERS), Vec::<String>::new());
        let with = |row: Format| {
            let mut rows = ROWS.to_vec();
            rows.push(row);
            registry_problems(&rows, MEMBERS)
        };
        let row = |name, marker, current| Format { name, owner: "shellcraft-engine", marker, current };
        for (bad, expect) in [
            (row("State", Marker::UserVersion, 1), "a format name is"),
            (row("a--b", Marker::UserVersion, 1), "a format name is"),
            (row("-a", Marker::UserVersion, 1), "a format name is"),
            (row("", Marker::UserVersion, 1), "a format name is"),
            (row("a/b", Marker::UserVersion, 1), "a format name is"),
            (row("state-1", Marker::UserVersion, 1), "a format name is"),
            (row("2", Marker::UserVersion, 1), "a format name is"),
            (Format { name: "cache", owner: "xtask", marker: Marker::UserVersion, current: 1 }, "not a `shellcraft-<name>` crate"),
            (Format { name: "cache", owner: "craft-codec", marker: Marker::UserVersion, current: 1 }, "not a `shellcraft-<name>` crate"),
            (row("config", Marker::UserVersion, 1), "more than one row"),
            (row("cache", Marker::UserVersion, 0), "versions start at 1"),
            (Format { name: "cache", owner: "shellcraft-store", marker: Marker::UserVersion, current: 1 }, "not a workspace member"),
            (row("cache", Marker::Tag("shellcraft-state-"), 1), "the prefix of the format `cache` is `shellcraft-cache-`"),
            (row("cache", Marker::Tag("cache-"), 1), "is `shellcraft-cache-`"),
            (row("cache", Marker::Key(""), 1), "not a bare TOML key"),
            (row("cache", Marker::Key("schema version"), 1), "not a bare TOML key"),
            (row("cache", Marker::Magic(b""), 1), "magic bytes are empty"),
            (row("cache", Marker::Magic(b"SCUI"), 1), "`cache` and `ui-state`"),
            (row("cache", Marker::Magic(b"SC"), 1), "`cache` and `ui-state`"),
            (row("cache", Marker::Magic(b"SCUIX"), 1), "`cache` and `ui-state`"),
            (row("cache", Marker::VersionTable(""), 1), "its version table ``"),
            (row("cache", Marker::VersionTable("2schema"), 1), "its version table `2schema`"),
            (row("cache", Marker::VersionTable("schema version"), 1), "its version table `schema version`"),
        ] {
            let problems = with(bad);
            assert_eq!(problems.len(), 1, "{bad:?}: {problems:?}");
            assert!(problems[0].contains(expect), "{bad:?}: {problems:?}");
        }
        assert_eq!(with(row("cache", Marker::Magic(b"SCJN"), 1)), Vec::<String>::new());
        assert_eq!(with(row("cache-v2", Marker::UserVersion, 1)), Vec::<String>::new());
        assert_eq!(with(row("cache", Marker::Key("schema_version"), 1)), Vec::<String>::new(), "rows may share a key");
    }

    #[test]
    fn the_owner_holds_fixtures_of_every_version() {
        let dir = temp_dir("fixtures");
        let fixtures = dir.join("crates/engine/tests/fixtures");
        let format = Format { name: "usage", owner: "shellcraft-engine", marker: Marker::UserVersion, current: 3 };
        let problems = |format: &Format| fixture_problems(&dir, format, &dir.join("crates/engine"), &[]).unwrap();
        let missing = problems(&format);
        write(&fixtures.join("usage/v1/usage.db"), "1");
        write(&fixtures.join("usage/v2/data/usage.db"), "2");
        write(&fixtures.join("usage/v3/usage.db"), "3");
        write(&fixtures.join("usage/.DS_Store"), "");
        let complete = problems(&format);
        write(&fixtures.join("usage/v4/usage.db"), "4");
        write(&fixtures.join("usage/v02/usage.db"), "2");
        write(&fixtures.join("usage/notes.txt"), "");
        std::fs::remove_file(fixtures.join("usage/v2/data/usage.db")).unwrap();
        write(&fixtures.join("usage/v2/data/.keep"), "");
        let broken = problems(&format);
        let later = problems(&Format { current: 6, ..format });
        write(&fixtures.join("config"), "not a folder");
        let not_a_folder = problems(&Format { name: "config", ..format });
        assert_eq!(missing, ["`usage`: crates/engine/tests/fixtures/usage is missing; each version from 1 to 3 has a folder there"]);
        assert_eq!(complete, Vec::<String>::new());
        assert_eq!(
            broken,
            [
                "`usage`: crates/engine/tests/fixtures/usage/notes.txt is not a version folder (v1 to v3)",
                "`usage`: crates/engine/tests/fixtures/usage/v02 is not a version folder (v1 to v3)",
                "`usage`: crates/engine/tests/fixtures/usage/v2 holds no file",
                "`usage`: crates/engine/tests/fixtures/usage/v4 is past the current version 3",
            ]
        );
        assert_eq!(
            later[later.len() - 1],
            "`usage`: crates/engine/tests/fixtures/usage has no folders v5 to v6; each version from 1 to 6 has a folder there",
            "{later:?}"
        );
        assert_eq!(not_a_folder, ["`config`: crates/engine/tests/fixtures/config is not a folder; each version from 1 to 3 has a folder there"]);
    }

    #[test]
    fn a_version_folder_needs_a_file_outside_packages_and_output_folders() {
        let dir = temp_dir("fixture-packages");
        let fixtures = dir.join("crates/engine/tests/fixtures/usage");
        let format = Format { name: "usage", owner: "shellcraft-engine", marker: Marker::UserVersion, current: 1 };
        let output = fixtures.join("v1/out");
        let problems = || fixture_problems(&dir, &format, &dir.join("crates/engine"), std::slice::from_ref(&output)).unwrap();
        write(&fixtures.join("v1/helper/Cargo.toml"), "");
        write(&fixtures.join("v1/helper/src/lib.rs"), "");
        write(&output.join("debug/usage.db"), "");
        let excluded_only = problems();
        write(&fixtures.join("v1/data/Cargo.toml/usage.db"), "1");
        let nested_fixture = problems();
        assert_eq!(excluded_only, ["`usage`: crates/engine/tests/fixtures/usage/v1 holds no file"]);
        assert_eq!(nested_fixture, Vec::<String>::new(), "a folder named Cargo.toml does not make a package");
    }

    #[test]
    fn excluded_folders_do_not_satisfy_fixture_requirements() {
        let dir = temp_dir("excluded-fixtures");
        let owner = dir.join("crates/engine");
        let format = Format { name: "usage", owner: "shellcraft-engine", marker: Marker::UserVersion, current: 1 };
        write(&owner.join("tests/fixtures/usage/v1/usage.db"), "1");
        for folder in ["tests", "tests/fixtures", "tests/fixtures/usage", "tests/fixtures/usage/v1"] {
            let excluded = owner.join(folder);
            let manifest = excluded.join("Cargo.toml");
            write(&manifest, "");
            let package = fixture_problems(&dir, &format, &owner, &[]).unwrap();
            std::fs::remove_file(&manifest).unwrap();
            let output = fixture_problems(&dir, &format, &owner, &[excluded]).unwrap();
            for problems in [package, output] {
                let message = format!("crates/engine/{folder} is inside another package or Cargo's output folders");
                assert!(problems.iter().any(|p| p.contains(&message) && p.contains("each version from 1 to 1")), "{problems:?}");
                if folder.ends_with("/v1") {
                    assert!(problems.iter().any(|p| p.contains("has no v1 folder")), "{problems:?}");
                }
            }
        }
    }

    #[test]
    fn a_folder_named_cargo_toml_does_not_make_a_package() {
        let dir = temp_dir("cargo-toml-folder");
        write(&dir.join("src/gen/Cargo.toml/keep.txt"), "");
        write(&dir.join("src/gen/tags.rs"), "");
        write(&dir.join("fuzz/Cargo.toml"), "");
        write(&dir.join("fuzz/src/main.rs"), "");
        assert_eq!(source_files(&dir, &[]).unwrap(), [dir.join("src/gen/tags.rs")]);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_manifest_makes_a_package() {
        let dir = temp_dir("linked-manifest");
        write(&dir.join("shared/Cargo.toml"), "");
        write(&dir.join("fuzz/src/main.rs"), "");
        write(&dir.join("src/lib.rs"), "");
        std::os::unix::fs::symlink(dir.join("shared/Cargo.toml"), dir.join("fuzz/Cargo.toml")).unwrap();
        assert_eq!(source_files(&dir, &[]).unwrap(), [dir.join("src/lib.rs")]);
    }

    #[cfg(unix)]
    #[test]
    fn a_special_file_named_cargo_toml_does_not_make_a_package() {
        let dir = temp_dir("special-manifest");
        write(&dir.join("src/gen/tags.rs"), "");
        let fifo = std::process::Command::new("mkfifo").arg(dir.join("src/gen/Cargo.toml")).status().unwrap();
        assert!(fifo.success(), "mkfifo: {fifo}");
        assert_eq!(source_files(&dir, &[]).unwrap(), [dir.join("src/gen/tags.rs")]);
    }

    #[cfg(unix)]
    #[test]
    fn an_output_folder_named_through_a_link_is_left_out() {
        let dir = temp_dir("linked-output");
        write(&dir.join("src/lib.rs"), "");
        write(&dir.join("build-out/debug/gen.rs"), "");
        std::os::unix::fs::symlink(dir.join("build-out"), dir.join("alias")).unwrap();
        assert_eq!(source_files(&dir, &with_resolved(&[dir.join("alias")])).unwrap(), [dir.join("src/lib.rs")]);
        let missing = source_files(&dir, &with_resolved(&[dir.join("missing")])).unwrap();
        assert_eq!(missing.len(), 2, "an output folder that does not exist leaves nothing out");
        let member = Member { name: "shellcraft-engine".into(), dir: dir.to_path_buf() };
        write(&dir.join("build-out/debug/tags.rs"), "const A: &str = \"shellcraft-state-1\";\n");
        let report = check(&dir, &[], std::slice::from_ref(&member), &[dir.join("alias")]).unwrap();
        assert_eq!((report.files, report.problems.len()), (1, 0), "{report:?}");
    }

    #[test]
    fn other_crates_hold_no_format_fixtures() {
        let dir = temp_dir("stray");
        let member = Member { name: "shellcraft-store".into(), dir: dir.join("crates/store") };
        let fixtures = member.dir.join("tests/fixtures");
        write(&fixtures.join("state/v1/state.json"), "{}");
        write(&fixtures.join("unknown/v1/data.bin"), "");
        write(&fixtures.join("inputs/sample.txt"), "");
        write(&fixtures.join("inputs/v1"), "a file, not a version folder");
        write(&fixtures.join("large/v4294967296/data.bin"), "");
        let problems = stray_fixture_problems(&dir, &member, ROWS, &[]).unwrap();
        assert_eq!(
            problems,
            [
                "`shellcraft-store`: crates/store/tests/fixtures/large holds fixtures of `large`, which has no row in the shellcraft-formats registry",
                "`shellcraft-store`: crates/store/tests/fixtures/state holds fixtures of `state`, which belongs to `shellcraft-engine`",
                "`shellcraft-store`: crates/store/tests/fixtures/unknown holds fixtures of `unknown`, which has no row in the shellcraft-formats registry",
            ]
        );
    }

    #[test]
    fn stray_fixture_scan_skips_excluded_folders() {
        let dir = temp_dir("excluded-stray-fixtures");
        let member = Member { name: "shellcraft-store".into(), dir: dir.join("crates/store") };
        write(&member.dir.join("tests/fixtures/helper/v1/input"), "");
        let members = std::slice::from_ref(&member);
        assert_eq!(check(&dir, &[], members, &[]).unwrap().problems.len(), 1);
        for folder in ["tests", "tests/fixtures", "tests/fixtures/helper", "tests/fixtures/helper/v1"] {
            let excluded = member.dir.join(folder);
            let manifest = excluded.join("Cargo.toml");
            write(&manifest, "");
            let package = check(&dir, &[], members, &[]).unwrap();
            std::fs::remove_file(&manifest).unwrap();
            let output = check(&dir, &[], members, &[excluded]).unwrap();
            assert!(package.problems.is_empty(), "{folder}: {package:?}");
            assert!(output.problems.is_empty(), "{folder}: {output:?}");
        }
    }

    #[test]
    fn scans_the_sources_of_each_crate_for_format_tags() {
        let dir = temp_dir("sources");
        let member = |name: &str, folder: &str| Member { name: name.into(), dir: dir.join(folder) };
        let members = [
            member("shellcraft-formats", "crates/formats"),
            member("shellcraft-engine", "crates/engine"),
            member("craft-codec", "crates/codec"),
            member(XTASK, "xtask"),
        ];
        let tagged = "const TAG: &str = \"shellcraft-state-\";\nconst OTHER: &str = \"shellcraft-other-1\";\n";
        write(&dir.join("crates/formats/src/lib.rs"), tagged);
        write(&dir.join("crates/engine/src/lib.rs"), &format!("// \"shellcraft-comment-1\"\n{tagged}"));
        write(&dir.join("crates/engine/src/deep/mod.RS"), "fn f() { let _ = \"shellcraft-deep-2\"; }\n");
        write(&dir.join("crates/engine/fuzz/Cargo.toml"), "");
        write(&dir.join("crates/engine/fuzz/src/main.rs"), tagged);
        write(&dir.join("crates/engine/out/gen.rs"), tagged);
        write(&dir.join("crates/engine/.hidden/gen.rs"), tagged);
        write(&dir.join("crates/codec/src/lib.rs"), tagged);
        write(&dir.join("xtask/src/main.rs"), tagged);
        let registry = &ROWS[..1];
        let report = check(&dir, &[], &members, &[dir.join("crates/engine/out")]);
        let with_rows = check(&dir, registry, &members[..2], &[dir.join("crates/engine/out")]);
        let report = report.unwrap();
        assert_eq!(
            report.problems,
            [
                "crates/formats/src/lib.rs:1 holds the format tag `shellcraft-state-`, and the shellcraft-formats registry has no row with that tag",
                "crates/formats/src/lib.rs:2 holds the format tag `shellcraft-other-1`, and the shellcraft-formats registry has no row with that tag",
                "crates/engine/src/deep/mod.RS:1 holds the format tag `shellcraft-deep-2`, and the shellcraft-formats registry has no row with that tag",
                "crates/engine/src/lib.rs:2 holds the format tag `shellcraft-state-`, and the shellcraft-formats registry has no row with that tag",
                "crates/engine/src/lib.rs:3 holds the format tag `shellcraft-other-1`, and the shellcraft-formats registry has no row with that tag",
            ]
        );
        assert_eq!((report.crates, report.files), (2, 3));
        let with_rows = with_rows.unwrap();
        assert!(
            with_rows.problems.contains(
                &"crates/engine/src/lib.rs:2 holds the format tag `shellcraft-state-`; code takes the tag of `state` from the shellcraft-formats registry"
                    .to_owned()
            ),
            "{with_rows:?}"
        );
        assert!(
            !with_rows.problems.iter().any(|p| p.starts_with("crates/formats/src/lib.rs:1")),
            "the registry holds the tags of its rows: {with_rows:?}"
        );
    }

    #[test]
    fn the_registry_holds_versions_of_its_rows_and_marked_lines_are_not_read() {
        let dir = temp_dir("versions");
        let file = dir.join("src/lib.rs");
        let source = [
            r#"const A: &str = "shellcraft-state-"; const B: &str = "shellcraft-state-2";"#,
            r#"const C: &str = "shellcraft-state-3"; const D: &str = "shellcraft-state-0";"#,
            r#"let name = format!("shellcraft-worker-{n}"); // format-tag-ok"#,
            r#"let name = format!("shellcraft-worker-{n}");"#,
            r#"let text = "format-tag-ok shellcraft-other-1"; /* format-tag-ok */"#,
        ]
        .join("\n");
        write(&file, &source);
        let registry = tag_problems(&dir, &file, &ROWS[..1], true, MAX_SOURCE_BYTES).unwrap();
        let other = tag_problems(&dir, &file, &ROWS[..1], false, MAX_SOURCE_BYTES).unwrap();
        assert_eq!(
            registry,
            [
                "src/lib.rs:2 holds the format tag `shellcraft-state-3`; the versions of `state` are 1 to 2",
                "src/lib.rs:2 holds the format tag `shellcraft-state-0`; the versions of `state` are 1 to 2",
                "src/lib.rs:4 holds the format tag `shellcraft-worker-`, and the shellcraft-formats registry has no row with that tag",
                "src/lib.rs:5 holds the format tag `shellcraft-other-1`, and the shellcraft-formats registry has no row with that tag",
            ]
        );
        assert_eq!(other.len(), 6, "{other:?}");
        assert!(!other.iter().any(|p| p.starts_with("src/lib.rs:3")), "{other:?}");
    }

    #[test]
    fn a_source_file_past_the_limit_is_a_problem() {
        let dir = temp_dir("limit");
        let file = dir.join("src/lib.rs");
        write(&file, "const A: &str = \"text\";\n");
        let over = tag_problems(&dir, &file, &[], false, 8).unwrap();
        let under = tag_problems(&dir, &file, &[], false, 1024).unwrap();
        assert_eq!(over, ["src/lib.rs: 24 bytes, more than the 8 bytes the format tag scan reads"]);
        assert_eq!(under, Vec::<String>::new());
    }

    #[test]
    fn scans_cooked_string_values_for_format_tags() {
        let dir = temp_dir("escaped-tags");
        let file = dir.join("src/lib.rs");
        let source = [
            r#"let _ = "\nshellcraft-state-1";"#,
            r#"let _ = b"\x73hellcraft-state-\x32";"#,
            r#"let _ = c"shellcr\u{0061_}ft-state-1";"#,
            "let _ = \"shell\\\r\n\t \n  craft-state-2\";",
            r##"let _ = r"\nshellcraft-state-1"; let _ = br#"\x73hellcraft-state-1"#; let _ = cr"\u{73}hellcraft-state-1";"##,
            r#"let _ = "\nshellcraft-state-1"; // format-tag-ok"#,
            r#"let _ = "shellcraft-state-1\r\tshellcraft-state-2\\\0shellcraft-state-1\'\"shellcraft-state-2";"#,
            r#"m!("x"r"shellcr\x61ft-state-1"); m!(r"y"r"shellcr\x61ft-state-2"); m!(b"z"cr"shellcr\x61ft-state-1"); m!('w'r"shellcr\x61ft-state-2");"#,
        ]
        .join("\n");
        write(&file, &source);
        let problems = tag_problems(&dir, &file, ROWS, false, MAX_SOURCE_BYTES).unwrap();
        let locations: Vec<_> = problems.iter().map(|p| p.split(';').next().unwrap()).collect();
        assert_eq!(
            locations,
            [
                "src/lib.rs:1 holds the format tag `shellcraft-state-1`",
                "src/lib.rs:2 holds the format tag `shellcraft-state-2`",
                "src/lib.rs:3 holds the format tag `shellcraft-state-1`",
                "src/lib.rs:4 holds the format tag `shellcraft-state-2`",
                "src/lib.rs:9 holds the format tag `shellcraft-state-1`",
                "src/lib.rs:9 holds the format tag `shellcraft-state-2`",
                "src/lib.rs:9 holds the format tag `shellcraft-state-1`",
                "src/lib.rs:9 holds the format tag `shellcraft-state-2`",
                "src/lib.rs:10 holds the format tag `shellcraft-state-1`",
                "src/lib.rs:10 holds the format tag `shellcraft-state-2`",
                "src/lib.rs:10 holds the format tag `shellcraft-state-1`",
                "src/lib.rs:10 holds the format tag `shellcraft-state-2`",
            ]
        );
    }

    #[test]
    fn reads_members_from_cargo_metadata() {
        let metadata = br#"{"packages":[{"name":"xtask","manifest_path":"/w/xtask/Cargo.toml"},{"name":"shellcraft-formats","manifest_path":"/w/crates/shellcraft-formats/Cargo.toml"}],"workspace_root":"/w","version":1}"#;
        let (root, members) = members(metadata).unwrap();
        assert_eq!(root, PathBuf::from("/w"));
        assert_eq!(
            members,
            [
                Member { name: "xtask".into(), dir: PathBuf::from("/w/xtask") },
                Member { name: "shellcraft-formats".into(), dir: PathBuf::from("/w/crates/shellcraft-formats") },
            ]
        );
        assert!(super::members(br#"{"packages":[]}"#).is_err());
        assert!(super::members(br#"{"packages":[{"name":"x"}],"workspace_root":"/w"}"#).is_err());
        assert!(super::members(b"not json").is_err());
    }
}
