//! `cargo xtask assets` and `cargo xtask brands`: scans over the files Git tracks or would add, as
//! `craft-xtask`'s `assets` module lists them (`git ls-files --cached --others --exclude-standard`).
//!
//! - `assets`: every asset file has a row in `ASSETS.md`. A file is an asset when its extension is in
//!   [`assets::ASSET_EXT`], or when it holds a NUL byte in its first [`BINARY_PROBE_BYTES`] bytes.
//!   The first cell of a row names the file's path in backticks. A path in backticks that holds a `/`
//!   in the License cell names a license file, which must be a listed file and a regular file below
//!   the repository root. A binary file at the root without an extension is reported even when it has
//!   a row, because no policy can select it.
//! - `brands`: user-visible text names no other terminal app ([`NAMES`]). The check reads the string
//!   literals and doc comments of Rust sources outside test code, the values of `description` and
//!   `keywords` fields in each `Cargo.toml` (every line of one that does not parse), and every line
//!   of the other text files. Test code is the items under `#[cfg(test)]`, a file or an item under
//!   `#![cfg(test)]`, and the files in a `tests` or `benches` folder or named `tests.rs`,
//!   `tests_*.rs` or `*_tests.rs`. A file with a NUL byte in its first [`BINARY_PROBE_BYTES`] bytes,
//!   a file that starts with a UTF-16 byte order mark, and a `Cargo.lock` are not read, and any other
//!   file larger than [`MAX_TEXT_BYTES`] is an error.
//!
//! A format identifier that the code matches may keep such a name in a Rust source: a string literal
//! on one line, the only literal of any kind on that line, with a comment on the line that holds [`MARKER`]. In a
//! text file other than a manifest or Markdown, a line that holds [`MARKER`] is not checked.
//!
//! Both checks run on one thread. Each runs `git ls-files` once and reads each listed file at most
//! once: `assets` reads the first [`BINARY_PROBE_BYTES`] bytes of each file that its extension does
//! not make an asset, and `brands` reads each file it scans whole, up to [`MAX_TEXT_BYTES`].

use std::collections::BTreeSet;
use std::fmt;
use std::io::Read;
use std::path::Path;

use craft_xtask::assets::{self, Listing, Policy, Violation};
use craft_xtask::runner::StepLog;

/// How `ASSETS.md` is read: the first cell of a row spells each file's path exactly, and the License
/// cell, column 1, may name license files.
pub const POLICY: Policy<'static> = Policy { license_column: Some(1), ..Policy::new("ASSETS.md") };

/// The number of bytes from the start of a file that the binary test reads.
pub const BINARY_PROBE_BYTES: usize = 8000;

/// The largest file `brands` reads: 8 MiB.
pub const MAX_TEXT_BYTES: u64 = 8 * 1024 * 1024;

/// The most names `brands` keeps and prints; it counts the names after them.
const MAX_LISTED_HITS: usize = 1000;

/// The most characters of a string literal or a line that `brands` keeps and prints with a name.
const MAX_CONTEXT_CHARS: usize = 100;

/// Marks a line that may name another terminal app.
pub const MARKER: &str = "brand-ok";

/// Other terminal apps' names, lower case. Each one matches as a whole word in any letter case: a
/// letter, a digit or `_` next to it makes it part of another word. The words of a name with a
/// space match with any run of white space between them, a line break included. In a manifest,
/// Markdown, a Rust doc comment or another text file, the words must be on the same line or on two
/// lines next to each other, so an empty line between them ends the match. In a parsed manifest, both
/// words must be in the same value.
///
/// The list leaves out names that ShellCraft's own text uses in another sense: `kitty` (a keyboard
/// protocol), `xterm` (a `TERM` value), `tmux` (a program ShellCraft drives), and crate names and
/// common words such as `hyper`, `warp` and `terminator`. The entry for Microsoft's terminal app also
/// matches the plain phrase, so text says "a terminal on Windows" instead.
pub const NAMES: &[&str] = &[
    "alacritty",        // brand-ok
    "cmux",             // brand-ok
    "ghostty",          // brand-ok
    "gnome terminal",   // brand-ok
    "guake",            // brand-ok
    "iterm",            // brand-ok
    "iterm2",           // brand-ok
    "konsole",          // brand-ok
    "mobaxterm",        // brand-ok
    "putty",            // brand-ok
    "securecrt",        // brand-ok
    "tabby",            // brand-ok
    "terminal.app",     // brand-ok
    "termius",          // brand-ok
    "tilix",            // brand-ok
    "wezterm",          // brand-ok
    "windows terminal", // brand-ok
    "zellij",           // brand-ok
];

/// The repository's files, from [`assets::list_files`].
fn list(root: &Path) -> Result<Listing, String> {
    assets::list_files(root, POLICY.max_git_output_bytes).map_err(|e| e.to_string())
}

/// `true` when `bytes` hold a NUL byte in their first [`BINARY_PROBE_BYTES`] bytes.
fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(BINARY_PROBE_BYTES).any(|&b| b == 0)
}

/// The first [`BINARY_PROBE_BYTES`] bytes of the file `path` below `root`.
fn head(root: &Path, path: &str) -> Result<Vec<u8>, String> {
    let fail = |e: std::io::Error| format!("read {path}: {e}");
    let file = std::fs::File::open(root.join(path)).map_err(fail)?;
    let mut bytes = Vec::with_capacity(BINARY_PROBE_BYTES);
    file.take(u64::try_from(BINARY_PROBE_BYTES).unwrap_or(u64::MAX)).read_to_end(&mut bytes).map_err(fail)?;
    Ok(bytes)
}

/// The extension of the file name in `path`, lower case, or `None` when it has none.
fn extension(path: &str) -> Option<String> {
    let name = path.rsplit('/').next().unwrap_or(path);
    Path::new(name).extension().and_then(|e| e.to_str()).filter(|e| !e.is_empty()).map(str::to_ascii_lowercase)
}

/// `true` when `path` (relative, with `/` between components) is a regular file below `root`,
/// reached through folders that are not symbolic links.
fn regular_file(root: &Path, path: &str) -> bool {
    let mut at = root.to_path_buf();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        at.push(part);
        let Ok(meta) = std::fs::symlink_metadata(&at) else { return false };
        let last = parts.peek().is_none();
        if (last && !meta.is_file()) || (!last && !meta.is_dir()) {
            return false;
        }
    }
    true
}

/// `true` when the license file `path` that a row names is in `listed`, the repository's files, and
/// is a [`regular_file`] below `root`.
fn license_file(listed: &BTreeSet<&str>, root: &Path, path: &str) -> bool {
    listed.contains(path) && regular_file(root, path)
}

/// The text of the attribution document `file` below `root`, which must be in `listed`, the
/// repository's files, and a [`regular_file`]. A document behind a symbolic link is an error.
fn document(listed: &BTreeSet<&str>, root: &Path, file: &str) -> Result<String, String> {
    if !license_file(listed, root, file) {
        return Err(format!("assets: {file} is not a regular file that Git tracks or would add"));
    }
    assets::read_document(root, file, POLICY.max_document_bytes).map_err(|e| e.to_string())
}

/// `cargo xtask assets`.
pub fn assets(root: &Path, log: &mut StepLog) -> Result<(), String> {
    log.command("cargo xtask assets");
    let listing = list(root)?;
    let listed: BTreeSet<&str> = listing.files.iter().map(String::as_str).collect();
    let md = document(&listed, root, POLICY.attribution_file)?;
    let mut binary = Vec::new();
    for path in listing.files.iter().filter(|p| !assets::is_asset(&POLICY, p)) {
        if is_binary(&head(root, path)?) {
            binary.push(path.clone());
        }
    }
    let (count, problems) = check_assets(&listing.files, &binary, &md, |p| license_file(&listed, root, p))?;
    if !problems.is_empty() {
        return Err(format!("assets: {} problems:\n  {}", problems.len(), problems.join("\n  ")));
    }
    println!("assets: {count} asset files have a row in {}", POLICY.attribution_file);
    if listing.skipped_entries > 0 {
        println!("assets: {} symbolic links and other entries that are not regular files were not checked", listing.skipped_entries);
    }
    Ok(())
}

/// Checks `files` (repository paths with `/`) against the attribution document `md`: the assets
/// [`POLICY`] selects, and the files in `binary` that it does not select. `license_exists` answers
/// whether a license file that a row names exists. Returns the number of assets and the problems.
pub fn check_assets(files: &[String], binary: &[String], md: &str, license_exists: impl Fn(&str) -> bool) -> Result<(usize, Vec<String>), String> {
    let report = assets::check(files, md, &POLICY, license_exists).map_err(|e| e.to_string())?;
    let mut count = report.assets;
    let mut problems: Vec<String> = report.violations.iter().map(ToString::to_string).collect();
    // Each binary file is checked under a policy that selects every file in its folder, or at the
    // repository root every file with its extension, and only the binary files are passed to it.
    let mut folders = BTreeSet::new();
    let mut extensions = BTreeSet::new();
    let mut checked = Vec::new();
    for path in binary.iter().filter(|p| !assets::is_asset(&POLICY, p)) {
        match (path.rsplit_once('/'), extension(path)) {
            (Some((folder, _)), _) => {
                folders.insert(folder);
                checked.push(path.clone());
            }
            (None, Some(ext)) => {
                extensions.insert(ext);
                checked.push(path.clone());
            }
            (None, None) => problems.push(format!("`{path}` is a binary file at the repository root without an extension; give it an extension or move it into a folder, and add its row")),
        }
    }
    if !checked.is_empty() {
        let folders: Vec<&str> = folders.into_iter().collect();
        let extensions: Vec<&str> = extensions.iter().map(String::as_str).collect();
        let policy = Policy { all_files_under: &folders, extra_ext: &extensions, ..Policy::new(POLICY.attribution_file) };
        let binary_report = assets::check(&checked, md, &policy, |_| true).map_err(|e| e.to_string())?;
        count += binary_report.assets;
        // The first report already holds the document's own problems.
        problems.extend(binary_report.violations.iter().filter(|v| matches!(v, Violation::Unattributed { .. })).map(ToString::to_string));
    }
    Ok((count, problems))
}

/// How `brands` reads a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A Rust source: its string literals and doc comments outside test code.
    Rust,
    /// A `Cargo.toml`: the values of its `description` and `keywords` fields, or every line when it
    /// does not parse as TOML, and no line takes the marker.
    Manifest,
    /// A Markdown file: every line, and no line takes the marker.
    Markdown,
    /// Any other text file: every line.
    Text,
}

/// How `brands` reads the file `path`, or `None` for test code and `Cargo.lock`, which it does not
/// read.
pub fn kind_of(path: &str) -> Option<Kind> {
    let name = path.rsplit('/').next().unwrap_or(path);
    if is_test_path(path) || name == "Cargo.lock" {
        return None;
    }
    Some(match extension(path).as_deref() {
        Some("rs") => Kind::Rust,
        Some("md") => Kind::Markdown,
        _ if name == "Cargo.toml" => Kind::Manifest,
        _ => Kind::Text,
    })
}

/// `true` for a path in a `tests` or `benches` folder, and for a Rust file named `tests.rs`,
/// `tests_*.rs` or `*_tests.rs`.
fn is_test_path(path: &str) -> bool {
    let mut parts = path.rsplit('/');
    let name = parts.next().unwrap_or(path);
    let test_file = name.strip_suffix(".rs").is_some_and(|stem| stem == "tests" || stem.starts_with("tests_") || stem.ends_with("_tests"));
    test_file || parts.any(|folder| folder == "tests" || folder == "benches")
}

/// `cargo xtask brands`.
pub fn brands(root: &Path, log: &mut StepLog) -> Result<(), String> {
    log.command("cargo xtask brands");
    let listing = list(root)?;
    let mut scanned = 0;
    let mut hits = Hits::default();
    for path in &listing.files {
        let Some(kind) = kind_of(path) else { continue };
        let Some(text) = read_text(root, path, MAX_TEXT_BYTES)? else { continue };
        scanned += 1;
        hits.add(scan(path, kind, &text));
    }
    if hits.count == 0 {
        println!("brands: {scanned} files name no other terminal app in user-visible text");
        return Ok(());
    }
    Err(format!(
        "brands: {} names of other terminal apps in user-visible text. Describe the feature in our own words; a format identifier that the code matches goes on a line with a `{MARKER}` comment:\n  {}",
        hits.count,
        hits.lines().join("\n  ")
    ))
}

/// The names found in the files read so far: the first [`MAX_LISTED_HITS`] of them and how many
/// there are.
#[derive(Debug, Default)]
struct Hits {
    listed: Vec<Hit>,
    count: usize,
}

impl Hits {
    fn add(&mut self, found: Vec<Hit>) {
        self.count += found.len();
        self.listed.extend(found.into_iter().take(MAX_LISTED_HITS.saturating_sub(self.listed.len())));
    }

    /// One line for each listed name, and a last line with the number of the others.
    fn lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self.listed.iter().map(ToString::to_string).collect();
        let others = self.count.saturating_sub(self.listed.len());
        if others > 0 {
            lines.push(format!("and {others} more"));
        }
        lines
    }
}

/// The text of the file `path` below `root`, or `None` for a binary file or UTF-16 text that starts
/// with a byte order mark, whatever its size. Bytes that are not UTF-8 read as U+FFFD. A text file
/// larger than `max_bytes` is an error.
fn read_text(root: &Path, path: &str, max_bytes: u64) -> Result<Option<String>, String> {
    let fail = |e: std::io::Error| format!("brands: read {path}: {e}");
    let too_large = || format!("brands: {path} is larger than {max_bytes} bytes, the most the check reads");
    let mut file = std::fs::File::open(root.join(path)).map_err(fail)?;
    let mut bytes = Vec::with_capacity(BINARY_PROBE_BYTES);
    (&mut file).take(u64::try_from(BINARY_PROBE_BYTES).unwrap_or(u64::MAX)).read_to_end(&mut bytes).map_err(fail)?;
    if is_binary(&bytes) || bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return Ok(None);
    }
    if file.metadata().map_err(fail)?.len() > max_bytes {
        return Err(too_large());
    }
    let read = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    file.take(max_bytes.saturating_add(1).saturating_sub(read)).read_to_end(&mut bytes).map_err(fail)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(too_large());
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// A name from [`NAMES`] found in a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// The file's repository path.
    pub path: String,
    /// The line, from 1: the first line of a string literal, or the first line that holds the name in
    /// other text, doc comments included.
    pub line: usize,
    /// The name, as [`NAMES`] writes it.
    pub name: &'static str,
    /// The string literal or the line that holds it, cut after [`MAX_CONTEXT_CHARS`] characters.
    pub context: String,
}

impl fmt::Display for Hit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // A control character, such as a line break or an escape sequence's ESC, prints as a space.
        let context: String = self.context.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        write!(f, "{}:{}: `{}` in \"{}\"", self.path, self.line, self.name, context)
    }
}

/// The names in the user-visible text of the file `path`, read as `kind`.
pub fn scan(path: &str, kind: Kind, text: &str) -> Vec<Hit> {
    let found = match kind {
        Kind::Rust => rust_hits(text),
        Kind::Manifest => manifest_hits(text),
        Kind::Markdown => line_hits(text, false, |_| true),
        Kind::Text => line_hits(text, true, |_| true),
    };
    found.into_iter().map(|(line, name, context)| Hit { path: path.to_owned(), line, name, context: cut(&context) }).collect()
}

/// `context` up to its first [`MAX_CONTEXT_CHARS`] characters, with `…` after them when it is longer.
fn cut(context: &str) -> String {
    match context.char_indices().nth(MAX_CONTEXT_CHARS) {
        Some((end, _)) => format!("{}…", context.get(..end).unwrap_or_default()),
        None => context.to_owned(),
    }
}

/// The [`NAMES`] that `text` holds as whole words, in any letter case and with any run of white
/// space between the words of a name.
pub fn names_in(text: &str) -> Vec<&'static str> {
    let mut lower = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !lower.is_empty() {
            lower.push(' ');
        }
        lower.push_str(&word.to_ascii_lowercase());
    }
    let part_of_word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    NAMES
        .iter()
        .copied()
        .filter(|name| {
            lower.match_indices(name).any(|(i, _)| {
                let before = lower.get(..i).and_then(|s| s.chars().next_back());
                let after = lower.get(i + name.len()..).and_then(|s| s.chars().next());
                !part_of_word(before) && !part_of_word(after)
            })
        })
        .collect()
}

/// `(line, name, line text)` for each name on the lines, numbered from 1, that `keep` selects. With
/// `marker`, a line that holds [`MARKER`] is passed over. A name whose words a line break splits
/// between two such lines is reported on the first of them.
fn line_hits(text: &str, marker: bool, keep: impl Fn(usize) -> bool) -> Vec<(usize, &'static str, String)> {
    let mut out = Vec::new();
    // The previous line, when it is checked.
    let mut previous: Option<&str> = None;
    for (i, line) in text.lines().enumerate() {
        if !keep(i + 1) || (marker && line.contains(MARKER)) {
            previous = None;
            continue;
        }
        let found = names_in(line);
        if let Some(before) = previous {
            let (last, first) = (before.split_whitespace().next_back(), line.split_whitespace().next());
            if let (Some(last), Some(first)) = (last, first) {
                let split = names_in(&format!("{last} {first}")).into_iter().filter(|name| name.contains(' ') && !found.contains(name));
                out.extend(split.map(|name| (i, name, format!("{} {}", before.trim(), line.trim()))));
            }
        }
        out.extend(found.into_iter().map(|name| (i + 1, name, line.trim().to_owned())));
        previous = Some(line);
    }
    out
}

/// `(line, name, text)` for each name in a decoded string value of a `description` or `keywords`
/// field of the manifest `text`, in line order. The scan includes inline tables in value arrays
/// and strings in field arrays, including nested arrays in both cases. A manifest that does not
/// parse as TOML is read whole.
fn manifest_hits(text: &str) -> Vec<(usize, &'static str, String)> {
    let Ok(doc) = toml_edit::Document::parse(text) else {
        return line_hits(text, false, |_| true);
    };
    let newlines: Vec<usize> = text.match_indices('\n').map(|(offset, _)| offset).collect();
    let mut hits = Vec::new();
    let mut tables: Vec<&dyn toml_edit::TableLike> = vec![doc.as_table()];
    let mut arrays = Vec::new();
    while let Some(table) = tables.pop() {
        for (name, item) in table.iter() {
            if matches!(name, "description" | "keywords")
                && let Some(value) = item.as_value()
            {
                manifest_value_hits(value, text, &newlines, &mut hits);
            }
            if let Some(inner) = item.as_table_like() {
                tables.push(inner);
            } else if let Some(array) = item.as_array_of_tables() {
                tables.extend(array.iter().map(|t| t as &dyn toml_edit::TableLike));
            } else if let Some(array) = item.as_array() {
                arrays.push(array);
                while let Some(array) = arrays.pop() {
                    for value in array.iter() {
                        match value {
                            toml_edit::Value::InlineTable(table) => tables.push(table),
                            toml_edit::Value::Array(array) => arrays.push(array),
                            _ => {}
                        }
                    }
                }
            }
        }
    }
    hits.sort_by_key(|&(line, _, _)| line);
    hits
}

/// Adds each name in the decoded string to `hits` once per value, including strings in arrays. An
/// empty line in the decoded string ends a match. Each hit uses the first matching line in the source span, with line numbers calculated from
/// `newlines`. If the name has no match in the span, the hit uses the span's starting line and the
/// decoded text.
fn manifest_value_hits(value: &toml_edit::Value, text: &str, newlines: &[usize], hits: &mut Vec<(usize, &'static str, String)>) {
    match value {
        toml_edit::Value::String(_) => {
            if let Some(decoded) = value.as_str()
                && let Some(span) = value.span()
                && let Some(raw) = text.get(span.clone())
            {
                let preceding_lines = newlines.partition_point(|&offset| offset < span.start);
                let raw_hits = line_hits(raw, false, |_| true);
                let mut seen = BTreeSet::new();
                for (_, name, _) in line_hits(decoded, false, |_| true) {
                    if !seen.insert(name) {
                        continue;
                    }
                    if let Some((line, _, context)) = raw_hits.iter().find(|(_, raw_name, _)| *raw_name == name) {
                        hits.push((line + preceding_lines, name, context.clone()));
                    } else {
                        hits.push((preceding_lines + 1, name, decoded.to_owned()));
                    }
                }
            }
        }
        toml_edit::Value::Array(array) => {
            for element in array.iter() {
                manifest_value_hits(element, text, newlines, hits);
            }
        }
        _ => {}
    }
}

/// `(line, name, text)` for each name in a string literal or a doc comment of the Rust source `src`
/// outside test code. A name in a string literal has the literal's first line and its text. A doc
/// comment is Markdown and reads as [`line_hits`] reads a Markdown file, so an empty line between the
/// words of a name ends the match. A string literal on one line, the only literal of any kind on that
/// line, is passed over when a comment on the line holds [`MARKER`].
fn rust_hits(src: &str) -> Vec<(usize, &'static str, String)> {
    let text = rust_text(src);
    let mut per_line: std::collections::BTreeMap<usize, usize> = std::collections::BTreeMap::new();
    // A literal in test code still shares its line with the others.
    let spans = text
        .literals
        .iter()
        .filter(|literal| literal.string)
        .map(|literal| (literal.first, literal.last))
        .chain(text.test_strings.iter().copied())
        .chain(text.others.iter().map(|&line| (line, line)));
    for (first, last) in spans {
        for line in first..=last {
            *per_line.entry(line).or_default() += 1;
        }
    }
    let mut out = Vec::new();
    for literal in &text.literals {
        if !literal.string {
            // The first line of the text is line `first` of the source.
            out.extend(line_hits(&literal.text, false, |_| true).into_iter().map(|(line, name, context)| (literal.first + line - 1, name, context)));
            continue;
        }
        let alone = literal.first == literal.last && per_line.get(&literal.first) == Some(&1);
        if alone && text.marked.contains(&literal.first) {
            continue;
        }
        out.extend(names_in(&literal.text).into_iter().map(|name| (literal.first, name, literal.text.clone())));
    }
    out
}

/// What `brands` reads in a Rust source.
#[derive(Debug, Default)]
struct RustText {
    /// The string literals and doc comments outside test code.
    literals: Vec<Literal>,
    /// The lines, from 1, of the comments that hold [`MARKER`].
    marked: BTreeSet<usize>,
    /// The first and last lines, from 1, of the string literals in test code.
    test_strings: Vec<(usize, usize)>,
    /// The line, from 1, of each other literal (a number, a char or byte, `true` or `false`), in
    /// test code and outside it.
    others: Vec<usize>,
}

/// A string literal or a doc comment: its first and last lines, from 1, and its text. A string
/// literal's text decodes its escapes as [`quoted`] does.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Literal {
    first: usize,
    last: usize,
    text: String,
    /// `true` for a string literal, `false` for a doc comment.
    string: bool,
}

/// A `#[cfg(test)]` whose item has not opened or ended yet: the brace depth and the `(` and `[`
/// nesting where it was seen, the `<` it has opened since, whether its `where` clause has started,
/// whether it is a generic parameter, which ends at the `>` of its list, whether the item is a
/// `const`, `static` or `let` declaration that ends at its `;`, whether a word after the attribute
/// has settled the item kind, and whether an assignment `=` has appeared at its level.
#[derive(Debug, Clone, Copy)]
struct Pending {
    depth: usize,
    nest: usize,
    angle: usize,
    in_where: bool,
    generic: bool,
    semi: bool,
    settled: bool,
    assigned: bool,
    /// The item is in a match guard, an arm's expression, or an expression statement.
    expr: bool,
    /// The scan has seen `as` and is reading the type before its first `<`.
    cast_type: bool,
    /// The scan has seen a `=>` at the item's level.
    arrow: bool,
    /// The scan is reading the condition of an `if` or `while`, the iterator of a `for` or the
    /// scrutinee of a `match`: a block that does not follow an operand belongs to it.
    cond: bool,
    /// The `if`, `match` and `while` expressions inside the condition, iterator or scrutinee whose
    /// body has not opened yet. A block that follows an operand opens the body of the innermost one.
    nested: usize,
    /// The scan is reading the pattern of a `for` before its `in`, or of a `let` in a condition
    /// before its `=`: every block belongs to it.
    pattern: bool,
    /// The scan is inside a closure's parameter list, between its `|` and `|`.
    closure: bool,
    /// The item is a parameter of a closure, which ends at the `|` that closes the closure's
    /// parameter list.
    parameter: bool,
    /// The item is a type alias, whose `=` is followed by a type.
    alias: bool,
    /// The item may be a field of a struct expression: it starts after a `{` or `,` directly inside
    /// a brace that is not a struct, union or variant body, outside a `where` clause, and no `:` or
    /// second name has followed its first name yet.
    field: bool,
    /// The scan has read the item's first name.
    named: bool,
    /// The item is a field of a struct expression or an enum variant, and the scan is reading its
    /// initializer or discriminant, which ends only at a `,` at its level or at the `}` that closes
    /// the struct expression or the enum body.
    init: bool,
}

/// The string literals and doc comments of the Rust source `src` outside items under
/// `#[cfg(test)]`, and the lines of its comments that hold [`MARKER`]. A source with
/// `#![cfg(test)]` outside any item has none, and neither does an item with `#![cfg(test)]` directly
/// inside its `{ … }`, such as an inline module or a function: its doc comments and attributes, the
/// code before the `{` and everything up to the matching `}` are test code. A `#![cfg(test)]` directly
/// inside the brackets or braces of a macro call has no effect. Both test attributes take effect only
/// outside other attributes.
///
/// The item under `#[cfg(test)]` usually ends at its first `{ … }` block, at a `;` at its level, or
/// at the `}`, `)` or `]` that closes the list holding it. A block followed by `else` continues the
/// item through its `else if` and `else` blocks. A block followed by `?` or by a `.` that does not
/// start `..` continues the item through the method calls, field accesses and `?` after it. A block
/// in a match arm's guard continues the arm to its `=>` and through the arm's expression. In an arm's
/// expression, a block followed by an operator continues the arm to its `,` or to the `}` that closes
/// the match, unless the code after the block reaches the next arm's `=>` first. A block
/// inside the item's own `<…>`, `(…)` or `[…]` does not end it. Neither does a block in the condition of an `if` or `while`, the iterator of a
/// `for` or the scrutinee of a `match` when the block does not follow an operand or a `..`, nor the
/// blocks of an `if`, `match` or `while` expression inside that condition, nor a block in a `for` pattern or in the pattern of a `let` in a condition. A `,` at that level ends
/// the item outside any `<` it opened, outside a `where` clause and outside a closure's parameter
/// list, which a `|` that does not follow an operand opens. In a match guard, in an arm's
/// expression after `=>`, after the `=` of a declaration or an enum discriminant outside any `<` the
/// item opened, after the `:` of a field in a struct expression, and in a statement that starts
/// with `while`, `match`, `for`, `loop` or `return`, a `<` outside open angle brackets that follows
/// an operand is a comparison or part of a shift operator, except that the first `<`
/// in a cast type opens generic arguments or a qualified path. A name, a literal (including a float
/// with a trailing dot) or a closing bracket ends an operand, and a postfix `?` preserves that
/// state. The scan ignores comments between tokens. A label can precede a `while`, `for` or `loop`
/// statement or a block. A `<` after a keyword such as `if` opens a qualified path. A `for` followed
/// by `<` is a lifetime binder in a type and does not start a statement. A `const`, `static` or `let`
/// declaration keeps going through initializer blocks and through commas after its assignment `=`.
/// A field of a struct expression keeps going through the blocks of its initializer after its `:`,
/// up to a `,` at its level or the `}` that closes the struct expression. An enum variant keeps going
/// through the blocks of its discriminant after its `=`, up to a `,` at its level or the `}` that
/// closes the enum body. A `return` or `break` keeps going through the blocks of its value, up to its
/// `;`, a `,` at its level or the `}` that closes the enclosing block. A `const fn` or an inline
/// `const { … }` ends at its block. A brace after `struct` or `union`, a brace after `enum`, and a
/// brace after a name directly inside an `enum` body open a body of field or variant declarations;
/// any other brace may hold the fields of a struct expression.
///
/// An item directly inside the `<…>` after `impl`, `for` or the name of a `fn`, `struct`, `enum`,
/// `union`, `trait` or `type`, or right after any other `<`, is a generic parameter: a lifetime, a
/// type or a `const`. The parameter, including one with a bound or a default, also ends at a `>` at
/// its level when it has no open `<` of its own and the `>` is outside `->` and `=>`. A parameter of
/// a closure also ends at the `|` that closes the closure's parameter list.
///
/// An outer doc comment (`///`, `/** … */`) and a string in an outer attribute belong to the item
/// after them. The scan reads them only when that item is outside `#[cfg(test)]`. Consecutive `///`
/// lines read as one text, and so do consecutive `//!` lines. A block doc comment reads without the
/// `*` that starts each of its lines ([`without_stars`]).
fn rust_text(src: &str) -> RustText {
    let b = src.as_bytes();
    let mut out = RustText::default();
    let (mut i, mut line, mut depth) = (0usize, 1usize, 0usize);
    // The depth at which the test item opened, and the open `(` and `[`.
    let (mut pending, mut test_depth, mut nest) = (None::<Pending>, None::<usize>, 0usize);
    // Whether the test item had passed a match arm's `=>` when its block at `test_depth` opened.
    let mut test_arrow = false;
    // The outer doc comments and outer attribute strings whose item has not started yet, the `nest`
    // outside the attribute now open, and whether that attribute is an inner one (`#![…]`).
    let (mut docs, mut in_attr, mut inner_attr) = (Vec::<Literal>::new(), None::<usize>, false);
    // The line of the last `///` comment in `docs`, while it is the last one there, and of the last
    // `//!` comment.
    let (mut line_doc, mut inner_doc) = (None::<usize>, None::<usize>);
    // Whether the last token outside comments ends an operand, and the first byte of that token.
    let (mut previous_operand, mut previous_token) = (false, None::<u8>);
    // The open brackets, innermost last: `(`, `[`, `{`, or `d` for a struct, union or variant body
    // and `e` for an enum body.
    let mut open = Vec::<u8>::new();
    // The depth, the `nest` and whether it is an `enum`, of a `struct`, `union` or `enum` whose body
    // has not opened yet, and whether a `where` clause has started and its `{` or `;` has not come.
    let (mut declaration, mut where_open) = (None::<(usize, usize, bool)>, false);
    // The index of the `<` that opens the generic parameter list of the last declaration, and the
    // depth, the `nest` and the count of open `<` of each generic parameter list now open, innermost
    // last.
    let (mut generics_start, mut generics) = (None::<usize>, Vec::<(usize, usize, usize)>::new());
    // The depth and the `nest` of the closure parameter list now open, and the index where the
    // pattern after the last `let` or `for` starts. A `|` there does not open a closure.
    let (mut closure_list, mut pattern_start) = (None::<(usize, usize)>, None::<usize>);
    // `previous_operand`, `previous_token`, `declaration` and `where_open` before the attribute now
    // open. They return to these values at its `]`, so the item after it is read as if the attribute
    // were not there.
    let mut before_attr = (false, None::<u8>, None::<(usize, usize, bool)>, false);
    // The index in `out.literals` where the item or statement the scan is in starts, and for each
    // open `{`, innermost last, the index of the item that holds it and whether the `{` can hold an
    // inner attribute of that item. The `{` of a macro call cannot.
    let (mut item_start, mut braces) = (0usize, Vec::<(usize, bool)>::new());
    let mut lookahead = Lookahead::default();
    while let Some(&c) = b.get(i) {
        let mut token = Some(c);
        let skip = test_depth.is_some() || pending.is_some();
        let starts_comment = c == b'/' && matches!(b.get(i + 1), Some(b'/' | b'*'));
        let space = c.is_ascii_whitespace() || other_space(b, i) > 0;
        // Outside strings and comments, a byte that is not ASCII is part of a name unless it starts
        // white space.
        let mut operand = c.is_ascii_alphanumeric() || (!c.is_ascii() && !space) || matches!(c, b'_' | b')' | b']' | b'}' | b'"' | b'\'');
        if !docs.is_empty() && in_attr.is_none() && !space && !starts_comment && c != b'#' {
            out.literals.append(&mut docs);
        }
        if let Some(p) = pending.as_mut().filter(|p| p.cast_type && depth == p.depth && nest == p.nest)
            && (matches!(c, b',' | b';' | b')' | b']' | b'}' | b'{' | b'=' | b'+' | b'%' | b'|' | b'^' | b'!' | b'?' | b'.')
                || (c == b'/' && !starts_comment)
                || (c == b'-' && b.get(i + 1) != Some(&b'>')))
        {
            p.cast_type = false;
        }
        match c {
            b'\n' => {
                line += 1;
                i += 1;
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                let end = b.iter().skip(i).position(|&x| x == b'\n').map_or(b.len(), |n| i + n);
                let comment = src.get(i..end).unwrap_or_default();
                if comment.contains(MARKER) {
                    out.marked.insert(line);
                }
                let text = comment.get(3..).unwrap_or_default();
                if comment.starts_with("//!") && !skip {
                    match out.literals.last_mut() {
                        Some(last) if inner_doc == Some(line - 1) && !last.string && last.last + 1 == line => {
                            last.last = line;
                            last.text.push('\n');
                            last.text.push_str(text);
                        }
                        _ => out.literals.push(Literal { first: line, last: line, text: text.to_owned(), string: false }),
                    }
                    inner_doc = Some(line);
                    item_start = out.literals.len();
                } else if comment.starts_with("///") && !comment.starts_with("////") && !skip {
                    match docs.last_mut() {
                        Some(last) if line_doc == Some(line - 1) => {
                            last.last = line;
                            last.text.push('\n');
                            last.text.push_str(text);
                        }
                        _ => docs.push(Literal { first: line, last: line, text: text.to_owned(), string: false }),
                    }
                    line_doc = Some(line);
                }
                i = end;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                // Block comments nest. `/** … */` and `/*! … */` are doc comments.
                let rest = b.get(i..).unwrap_or_default();
                let inner = rest.starts_with(b"/*!");
                let doc = (rest.starts_with(b"/**") && !rest.starts_with(b"/***") && !rest.starts_with(b"/**/")) || inner;
                let (start, first) = (i, line);
                let mut nest = 0usize;
                while i < b.len() {
                    let rest = b.get(i..).unwrap_or_default();
                    if rest.starts_with(b"/*") {
                        nest += 1;
                        i += 2;
                    } else if rest.starts_with(b"*/") {
                        nest = nest.saturating_sub(1);
                        i += 2;
                        if nest == 0 {
                            break;
                        }
                    } else {
                        if rest.starts_with(MARKER.as_bytes()) {
                            out.marked.insert(line);
                        }
                        line += usize::from(rest.first() == Some(&b'\n'));
                        i += 1;
                    }
                }
                if doc && !skip {
                    let text = without_stars(src.get(start + 3..i.saturating_sub(2).max(start + 3)).unwrap_or_default());
                    let literal = Literal { first, last: line, text, string: false };
                    if inner {
                        out.literals.push(literal);
                        item_start = out.literals.len();
                    } else {
                        docs.push(literal);
                        line_doc = None;
                    }
                }
            }
            b'"' => {
                let first = line;
                let (text, end) = quoted(b, i + 1, &mut line);
                i = end;
                if !skip {
                    let literal = Literal { first, last: line, text, string: true };
                    if in_attr.is_some() && !inner_attr {
                        // A string in an outer attribute waits, with the doc comments, for the item
                        // after it.
                        docs.push(literal);
                        line_doc = None;
                    } else {
                        out.literals.push(literal);
                        // A string in an inner attribute belongs to the item that holds the attribute.
                        if in_attr.is_some() {
                            item_start = out.literals.len();
                        }
                    }
                } else {
                    out.test_strings.push((first, line));
                }
            }
            b'\'' => {
                let quote = i;
                i = after_quote(src, quote);
                if i > quote + 1 {
                    // A char or byte literal.
                    out.others.push(line);
                }
                if i == quote + 1 && pending.is_some_and(|p| !p.settled && depth == p.depth && nest == p.nest) {
                    let start = if b.get(i..i + 2) == Some(b"r#".as_slice()) { i + 2 } else { i };
                    let label_end = start + b.iter().skip(start).take_while(|&&x| x.is_ascii_alphanumeric() || x == b'_' || !x.is_ascii()).count();
                    if label_end > start && next_code_byte(b, label_end) == Some(b':') {
                        i = label_end;
                    }
                }
            }
            b'#' if in_attr.is_none() && depth == 0 && nest == 0 && matches!(test_attribute(b, i), Some((true, _))) => {
                return RustText::default();
            }
            b'#' if in_attr.is_none()
                && test_attribute(b, i).is_some_and(|(inner, _)| {
                    !inner || (!skip && open.last() != Some(&b'(') && open.last() != Some(&b'[') && braces.last().is_some_and(|&(_, holds)| holds))
                }) =>
            {
                let (inner, end) = test_attribute(b, i).unwrap_or((false, i + 1));
                if inner {
                    // The item that holds this `{`, such as a module or a function, is test code from
                    // its first doc comment or attribute to the matching `}`.
                    let start = braces.last().map_or(out.literals.len(), |&(start, _)| start);
                    let above = out.literals.drain(start.min(out.literals.len())..).filter(|literal| literal.string);
                    out.test_strings.extend(above.map(|literal| (literal.first, literal.last)));
                    test_depth = Some(depth.saturating_sub(1));
                    test_arrow = false;
                } else if pending.is_none() {
                    let generic = previous_token == Some(b'<') || generics.last() == Some(&(depth, nest, 1));
                    let parameter = matches!(previous_token, Some(b'|' | b',')) && closure_list == Some((depth, nest));
                    let field = matches!(previous_token, Some(b'{' | b',')) && open.last() == Some(&b'{') && !where_open && !generic && !parameter;
                    pending = Some(Pending {
                        depth,
                        nest,
                        angle: 0,
                        in_where: false,
                        generic,
                        semi: false,
                        settled: false,
                        assigned: false,
                        expr: false,
                        cast_type: false,
                        arrow: false,
                        cond: false,
                        nested: 0,
                        pattern: false,
                        closure: false,
                        parameter,
                        alias: false,
                        field,
                        named: false,
                        init: false,
                    });
                }
                // The doc comments and attribute strings above belong to the test item.
                out.test_strings.extend(docs.drain(..).filter(|literal| literal.string).map(|literal| (literal.first, literal.last)));
                // A comment inside the attribute can hold the marker for its line.
                for (n, part) in src.get(i..end).unwrap_or_default().split('\n').enumerate() {
                    if part.contains(MARKER) {
                        out.marked.insert(line + n);
                    }
                }
                line += b.get(i..end).unwrap_or_default().iter().filter(|&&x| x == b'\n').count();
                i = end;
            }
            b'#' if attribute_start(b, i).is_some() => {
                // Another attribute: the doc comments above wait for the item after it.
                if in_attr.is_none() {
                    in_attr = Some(nest);
                    inner_attr = attribute_start(b, i) == Some(true);
                    before_attr = (previous_operand, previous_token, declaration, where_open);
                }
                i += 1;
            }
            b'{' => {
                // A `const`, `static` or `let` keeps its exclusion through the blocks of its
                // initializer, up to its `;`, and a field of a struct expression through the blocks of
                // its initializer, up to its `,` or the closing `}`. A block inside the item's `<…>`,
                // `(…)` or `[…]`, such as a const expression in its generics or a parameter type, does
                // not end the item. Nor does a block in a pattern, a block in a closure's parameter
                // list, or a block in a condition that does not follow an operand or a `..`, as in
                // `if { … } { … }`, `for x in { … } { … }` or `for x in unsafe { … } { … }`. A block
                // that follows an operand in a condition opens the body of an `if`, `match` or `while`
                // inside it, as in `for x in match y { … } { … }`, while one has no body yet.
                let nested_body = (previous_operand || previous_token == Some(b'.'))
                    && pending
                        .as_mut()
                        .filter(|p| depth == p.depth && nest == p.nest && p.angle == 0 && p.cond && p.nested > 0 && !p.pattern && !p.closure)
                        .map(|p| p.nested -= 1)
                        .is_some();
                let inner = nested_body
                    || pending.is_some_and(|p| {
                        depth > p.depth
                            || nest > p.nest
                            || p.angle > 0
                            || (depth == p.depth
                                && nest == p.nest
                                && (p.pattern || p.closure || (p.cond && !previous_operand && previous_token != Some(b'.'))))
                    });
                if !inner && !pending.is_some_and(|p| p.semi || p.init) {
                    if let Some(p) = pending.filter(|_| test_depth.is_none()) {
                        test_depth = Some(depth);
                        test_arrow = p.arrow;
                    }
                    pending = None;
                }
                let kind = match declaration.take() {
                    Some((d, n, is_enum)) if d == depth && n == nest => {
                        if is_enum {
                            b'e'
                        } else {
                            b'd'
                        }
                    }
                    other => {
                        declaration = other;
                        if open.last() == Some(&b'e')
                            && previous_operand
                            && previous_token.is_some_and(|t| t.is_ascii_alphanumeric() || t == b'_' || !t.is_ascii())
                        {
                            b'd'
                        } else {
                            b'{'
                        }
                    }
                };
                open.push(kind);
                braces.push((item_start, previous_token != Some(b'!')));
                item_start = out.literals.len();
                where_open = false;
                depth += 1;
                i += 1;
            }
            b'}' => {
                open.pop();
                // A block inside brackets, or followed by `>` or `,` as in `Foo<{ 1 }, u8>`, is part of
                // its item. Any other block ends the item or statement before the next one.
                let held = braces.pop().map_or(0, |(start, _)| start);
                let goes_on = matches!(open.last(), Some(b'(' | b'[')) || matches!(next_code_byte(b, i + 1), Some(b'>' | b','));
                item_start = if goes_on { held } else { out.literals.len() };
                depth = depth.saturating_sub(1);
                generics.retain(|&(d, _, _)| d <= depth);
                closure_list = closure_list.filter(|&(d, _)| d <= depth);
                if test_depth == Some(depth) {
                    test_depth = None;
                    // A test `if` keeps its exclusion through its `else if` and `else` blocks, a test
                    // match arm through the rest of a guard that holds a block, and a test item through
                    // the method calls, field accesses and `?` after its block. A `..` after the block
                    // starts a range pattern in the next arm. In a test arm's expression, a block
                    // followed by an operator keeps the arm going to its `,` or to the `}` that closes
                    // the match; the block ends the arm when the code after it reaches the next arm's
                    // `=>` first.
                    let next = skip_trivia(b, i + 1);
                    let is_else = b.get(next..).is_some_and(|rest| rest.starts_with(b"else")) && !name_byte_at(b, next + 4);
                    let postfix = match b.get(next) {
                        Some(b'?') => true,
                        Some(b'.') => b.get(next + 1) != Some(&b'.'),
                        _ => false,
                    };
                    let ends = matches!(b.get(next), None | Some(b',' | b'}' | b')' | b']' | b';' | b'#'));
                    let arrow = !ends && lookahead.reaches_arm_arrow(src, i + 1, (depth, nest));
                    if is_else || postfix || (test_arrow && !ends && !arrow) || (!test_arrow && arrow) {
                        pending = Some(Pending {
                            depth,
                            nest,
                            angle: 0,
                            in_where: false,
                            generic: false,
                            semi: false,
                            settled: true,
                            assigned: false,
                            expr: true,
                            cast_type: false,
                            arrow: test_arrow,
                            cond: false,
                            nested: 0,
                            pattern: false,
                            closure: false,
                            parameter: false,
                            alias: false,
                            field: false,
                            named: false,
                            init: false,
                        });
                    }
                }
                if pending.is_some_and(|p| depth < p.depth) {
                    pending = None;
                }
                i += 1;
            }
            b';' => {
                // A `;` at the attribute's level ends an item such as `#[cfg(test)] mod name;` or
                // a `const`, `static` or `let` declaration, even after an assignment. The `;` in
                // `[&str; 2]` is inside brackets and does not end the item.
                if pending.is_some_and(|p| depth <= p.depth && nest <= p.nest) {
                    pending = None;
                }
                // A unit or tuple struct opens no body.
                if declaration.is_some_and(|(d, n, _)| depth <= d && nest <= n) {
                    declaration = None;
                }
                where_open = false;
                closure_list = closure_list.filter(|&list| list != (depth, nest));
                if !matches!(open.last(), Some(b'(' | b'[')) {
                    item_start = out.literals.len();
                }
                i += 1;
            }
            b',' => {
                // A `,` at the item's level ends it outside any `<` it opened, outside a `where`
                // clause and outside a closure's parameter list. This includes a generic parameter
                // with a default. A `semi` item continues through commas after its assignment `=`.
                if pending.is_some_and(|p| depth == p.depth && nest == p.nest && p.angle == 0 && !p.in_where && !p.closure && !(p.semi && p.assigned))
                {
                    pending = None;
                }
                i += 1;
            }
            b'=' => {
                let previous = i.checked_sub(1).and_then(|j| b.get(j));
                if !matches!(previous, Some(b'=' | b'!' | b'<' | b'>'))
                    && !matches!(b.get(i + 1), Some(b'=' | b'>'))
                    && let Some(p) = pending.as_mut().filter(|p| depth == p.depth && nest == p.nest)
                {
                    p.assigned = true;
                    p.pattern = false;
                    // An expression follows the `=` of a declaration or an enum discriminant, but a
                    // type follows the `=` of a type alias, of an associated type binding inside `<…>`
                    // and of a generic parameter's default.
                    if p.angle == 0 && !p.generic && !p.alias {
                        p.expr = true;
                        // An enum discriminant goes on through the blocks in it, up to its `,` or the
                        // `}` that closes the enum body.
                        if open.last() == Some(&b'e') {
                            p.init = true;
                        }
                    }
                }
                if b.get(i + 1) == Some(&b'>')
                    && let Some(p) = pending.as_mut().filter(|p| depth == p.depth && nest == p.nest)
                {
                    p.expr = true;
                    p.generic = false;
                    p.settled = true;
                    p.arrow = true;
                    p.cond = false;
                    p.nested = 0;
                    p.pattern = false;
                    // A `|` before a pattern did not open a closure.
                    p.closure = false;
                }
                if b.get(i + 1) == Some(&b'>') {
                    closure_list = closure_list.filter(|&list| list != (depth, nest));
                }
                i += 1;
            }
            b':' if b.get(i + 1) == Some(&b':') => i += 2,
            b':' => {
                // The `:` after the first name of a field in a struct expression starts its
                // initializer, an expression.
                if let Some(p) = pending.as_mut().filter(|p| depth == p.depth && nest == p.nest) {
                    if p.field && p.named && p.angle == 0 {
                        p.expr = true;
                        p.init = true;
                    }
                    p.field = false;
                }
                i += 1;
            }
            b'?' => {
                operand = previous_operand;
                i += 1;
            }
            b'.' => {
                operand = ends_float(b, i);
                i += 1;
            }
            b'<' => {
                if generics_start == Some(i) {
                    generics.push((depth, nest, 1));
                } else if let Some((_, _, angle)) = generics.last_mut().filter(|&&mut (d, n, _)| (d, n) == (depth, nest)) {
                    *angle += 1;
                }
                if let Some(p) = pending.as_mut().filter(|p| depth == p.depth && nest == p.nest) {
                    let next = b.get(i + 1);
                    if p.expr && p.angle == 0 && previous_operand && (!p.cast_type || next == Some(&b'=')) {
                        i += usize::from(next == Some(&b'<'));
                    } else {
                        p.angle += 1;
                    }
                    p.cast_type = false;
                }
                i += 1;
            }
            b'>' => {
                // At the item's level, a `>` outside `->` and `=>` closes an open `<` if there is
                // one. With no open `<`, it ends only a generic parameter. After a `->`, a `<` in the
                // return type opens generic arguments, as after `as`.
                let arrow = i > 0 && matches!(b.get(i - 1), Some(b'-' | b'='));
                if !arrow && let Some((_, _, angle)) = generics.last_mut().filter(|&&mut (d, n, _)| (d, n) == (depth, nest)) {
                    *angle -= 1;
                    if *angle == 0 {
                        generics.pop();
                    }
                }
                if i > 0
                    && b.get(i - 1) == Some(&b'-')
                    && let Some(p) = pending.as_mut().filter(|p| depth == p.depth && nest == p.nest && p.angle == 0)
                {
                    p.cast_type = true;
                }
                if let Some(p) = pending.as_mut().filter(|p| !arrow && depth == p.depth && nest == p.nest) {
                    if p.angle == 0 && p.generic {
                        pending = None;
                    } else {
                        p.cast_type = false;
                        operand = p.angle == 1;
                        p.angle = p.angle.saturating_sub(1);
                    }
                }
                i += 1;
            }
            b'|' => {
                // At the item's level, a `|` that does not follow an operand opens a closure's
                // parameter list and the next `|` closes it. A `||` is an operator or a closure with
                // no parameters. In the pattern of a `let` or `for`, a leading `|` starts the pattern.
                // The `|` that closes the list also ends a test parameter in it.
                let double = b.get(i + 1) == Some(&b'|');
                let closes = closure_list == Some((depth, nest));
                if closes {
                    closure_list = None;
                } else if !double && !previous_operand && pattern_start != Some(i) {
                    closure_list = Some((depth, nest));
                }
                match pending.as_mut().filter(|p| depth == p.depth && nest == p.nest && p.angle == 0) {
                    Some(p) if closes && p.parameter => pending = None,
                    Some(p) if p.closure => p.closure = false,
                    Some(_) if double => i += 1,
                    None if double && !closes => i += 1,
                    Some(p) if !previous_operand && !p.pattern => p.closure = true,
                    _ => {}
                }
                i += 1;
            }
            b'(' | b'[' => {
                open.push(c);
                nest += 1;
                i += 1;
            }
            b')' | b']' => {
                open.pop();
                nest = nest.saturating_sub(1);
                generics.retain(|&(_, n, _)| n <= nest);
                closure_list = closure_list.filter(|&(_, n)| n <= nest);
                if pending.is_some_and(|p| nest < p.nest) {
                    pending = None;
                }
                if in_attr == Some(nest) {
                    in_attr = None;
                    (operand, token, declaration, where_open) = before_attr;
                }
                i += 1;
            }
            c if c.is_ascii_digit() => {
                // A number: digits, letters and `_`, one `.` before a digit, and a sign after the
                // exponent of a decimal number. A digit after a name's non-ASCII byte is part of the
                // name.
                let in_name = name_byte_before(b, i);
                let start = i;
                i += 1;
                // A tuple index such as `0` can be the name of a field in a struct expression.
                if !in_name && let Some(p) = pending.as_mut().filter(|p| p.field && depth == p.depth && nest == p.nest) {
                    if p.named {
                        p.field = false;
                    }
                    p.named = true;
                }
                if !in_name {
                    let hex = b.get(start..start + 2).is_some_and(|p| p.eq_ignore_ascii_case(b"0x"));
                    loop {
                        let spelled = b.get(start..i).unwrap_or_default();
                        match b.get(i) {
                            Some(x) if x.is_ascii_alphanumeric() || *x == b'_' => i += 1,
                            Some(b'.') if b.get(i + 1).is_some_and(u8::is_ascii_digit) && !spelled.contains(&b'.') => i += 1,
                            Some(b'+' | b'-')
                                if !hex && matches!(spelled.last(), Some(b'e' | b'E')) && b.get(i + 1).is_some_and(u8::is_ascii_digit) =>
                            {
                                i += 1;
                            }
                            _ => break,
                        }
                    }
                    out.others.push(line);
                }
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                while b.get(i).is_some_and(|x| x.is_ascii_alphanumeric() || *x == b'_') {
                    i += 1;
                }
                // Treat raw identifiers such as `r#if` and `r#where` as names. A word next to a
                // non-ASCII byte is part of a name such as `πif` or `ifπ`, unless that byte starts white
                // space such as U+200E.
                let raw = (start >= 2 && b.get(start - 2..start) == Some(b"r#".as_slice())) || name_byte_before(b, start) || name_byte_at(b, i);
                let word = b.get(start..i);
                operand = raw || !word.is_some_and(precedes_operand);
                if !raw && matches!(word, Some(b"true" | b"false")) {
                    out.others.push(line);
                }
                if !raw && matches!(word, Some(b"where")) {
                    where_open = true;
                }
                if !raw && let Some(start) = word.and_then(|word| generics_after(b, i, word)) {
                    generics_start = Some(start);
                }
                if !raw && matches!(word, Some(b"let" | b"for")) {
                    pattern_start = Some(skip_trivia(b, i));
                }
                // `union` is a keyword only before a name.
                if !raw
                    && (matches!(word, Some(b"struct" | b"enum"))
                        || (word == Some(b"union")
                            && b.get(skip_trivia(b, i)).is_some_and(|x| x.is_ascii_alphabetic() || *x == b'_' || !x.is_ascii())))
                {
                    declaration = Some((depth, nest, word == Some(b"enum")));
                }
                if let Some(p) = pending.as_mut().filter(|p| depth == p.depth && nest == p.nest) {
                    // The `r` of a raw identifier is not a name of its own, and neither is a word that
                    // continues a name after a non-ASCII character, as in `aπb`.
                    if p.field && !(word == Some(b"r") && b.get(i) == Some(&b'#')) && !name_byte_before(b, start) {
                        if p.named {
                            p.field = false;
                        }
                        p.named = true;
                    }
                    match word {
                        Some(b"as") if !raw && p.expr && p.angle == 0 => p.cast_type = true,
                        Some(b"where") if !raw => p.in_where = true,
                        Some(b"if") if !raw => {
                            // An `if` inside a condition is an expression whose body opens later.
                            if p.cond && !p.pattern {
                                p.nested += 1;
                            }
                            p.expr = true;
                            p.generic = false;
                            p.settled = true;
                            p.cond = true;
                        }
                        // A statement that starts with one of these is an expression. The value of a
                        // `return` or `break` goes on through the blocks in it, up to its `;`, its `,`
                        // or the `}` that closes the enclosing block.
                        Some(word @ (b"while" | b"match" | b"for" | b"loop" | b"return" | b"break"))
                            if !raw && !p.settled && (word != b"for" || next_code_byte(b, i) != Some(b'<')) =>
                        {
                            p.expr = true;
                            p.generic = false;
                            p.settled = true;
                            p.cond = matches!(word, b"while" | b"match" | b"for");
                            p.pattern = word == b"for";
                            p.init = matches!(word, b"return" | b"break");
                        }
                        Some(b"in") if !raw && p.pattern => p.pattern = false,
                        Some(b"let") if !raw && p.cond => p.pattern = true,
                        Some(b"match" | b"while") if !raw && p.cond && !p.pattern => p.nested += 1,
                        _ if p.cast_type
                            && (raw || !matches!(word, Some(b"const" | b"mut" | b"dyn" | b"impl")))
                            && !(word == Some(b"r") && b.get(i) == Some(&b'#'))
                            && !name_byte_at(b, i) =>
                        {
                            let next = b.get(skip_trivia(b, i)..).unwrap_or_default();
                            p.cast_type = next.starts_with(b"<") || next.starts_with(b"::");
                        }
                        _ if p.settled => {}
                        // An inline `const { … }` block ends at its block.
                        Some(b"const") if next_code_byte(b, i) == Some(b'{') => p.settled = true,
                        Some(b"const" | b"static" | b"let") if !p.generic => p.semi = true,
                        Some(b"pub" | b"unsafe" | b"async" | b"extern" | b"default") => {}
                        Some(b"type") if !raw => {
                            p.alias = true;
                            p.settled = true;
                        }
                        Some(b"fn") => {
                            p.semi = false;
                            p.settled = true;
                        }
                        _ => p.settled = true,
                    }
                }
                // Raw strings: `r"…"`, `r#"…"#`, `br"…"` and `cr"…"`. `b"…"` and `c"…"` read as plain
                // strings on the next pass.
                let hashes = b.iter().skip(i).take_while(|&&h| h == b'#').count();
                if matches!(word, Some(b"r" | b"br" | b"cr")) && b.get(i + hashes) == Some(&b'"') {
                    let first = line;
                    let body = i + hashes + 1;
                    let close: Vec<u8> = std::iter::once(b'"').chain(std::iter::repeat_n(b'#', hashes)).collect();
                    let end = (body..b.len()).find(|&j| b.get(j..).is_some_and(|rest| rest.starts_with(&close))).unwrap_or(b.len());
                    let text = src.get(body..end).unwrap_or_default().to_owned();
                    line += text.matches('\n').count();
                    i = (end + close.len()).min(b.len());
                    if !skip {
                        let literal = Literal { first, last: line, text, string: true };
                        if in_attr.is_some() && !inner_attr {
                            docs.push(literal);
                            line_doc = None;
                        } else {
                            out.literals.push(literal);
                            if in_attr.is_some() {
                                item_start = out.literals.len();
                            }
                        }
                    } else {
                        out.test_strings.push((first, line));
                    }
                }
            }
            c if !c.is_ascii() && !space => {
                // A name that starts with a character that is not ASCII, such as `π` or `r#π`, can be
                // the name of a field.
                if !name_byte_before(b, i)
                    && let Some(p) = pending.as_mut().filter(|p| p.field && depth == p.depth && nest == p.nest)
                {
                    if p.named {
                        p.field = false;
                    }
                    p.named = true;
                }
                i += 1;
            }
            _ if space => i += other_space(b, i).max(1),
            _ => i += 1,
        }
        if !starts_comment && !space {
            previous_operand = operand;
            previous_token = token;
        }
    }
    out.literals.append(&mut docs);
    // A doc comment is added after the string literals in the attributes below it.
    out.literals.sort_by_key(|literal| literal.first);
    out
}

/// Reads a `"…"` literal whose text starts at `i`: the text, and the index after the closing quote.
/// The text decodes `\"`, `\\`, `\'`, `\n`, `\r`, `\t`, `\0`, `\xHH` and `\u{…}`, and bytes that are
/// not UTF-8 read as U+FFFD. A line continuation, before LF or CRLF, adds nothing, and any other
/// escape reads as a space.
/// `line` counts the line breaks the literal holds.
fn quoted(b: &[u8], mut i: usize, line: &mut usize) -> (String, usize) {
    let mut text = Vec::new();
    while let Some(&c) = b.get(i) {
        match c {
            b'"' => break,
            b'\\' => {
                match b.get(i + 1) {
                    Some(&e @ (b'"' | b'\\' | b'\'')) => text.push(e),
                    Some(b'n') => text.push(b'\n'),
                    Some(b'r') => text.push(b'\r'),
                    Some(b't') => text.push(b'\t'),
                    Some(b'0') => text.push(0),
                    Some(b'x') => {
                        // `\xHH`: a byte above 0x7F comes from a byte or C string and is kept, so the
                        // bytes of a UTF-8 sequence decode together.
                        let value = b.get(i + 2..i + 4).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
                        match value {
                            Some(v) => {
                                text.push(v);
                                i += 2;
                            }
                            None => text.push(b' '),
                        }
                    }
                    Some(b'u') if b.get(i + 2) == Some(&b'{') => {
                        // `\u{…}`: one to six hex digits, with any number of underscores after the
                        // first.
                        let spelled = b.iter().skip(i + 3).take_while(|&&x| x.is_ascii_hexdigit() || x == b'_').count();
                        let close = Some(i + 3 + spelled).filter(|&end| b.get(end) == Some(&b'}'));
                        let value = close
                            .and_then(|end| b.get(i + 3..end))
                            .filter(|spelling| spelling.first().is_some_and(u8::is_ascii_hexdigit))
                            .map(|spelling| spelling.iter().filter(|&&d| d != b'_').copied().collect::<Vec<u8>>())
                            .filter(|digits| digits.len() <= 6)
                            .and_then(|digits| String::from_utf8(digits).ok())
                            .and_then(|digits| u32::from_str_radix(&digits, 16).ok())
                            .and_then(char::from_u32);
                        match (value, close) {
                            (Some(c), Some(end)) => {
                                text.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                                i = end - 1;
                            }
                            _ => text.push(b' '),
                        }
                    }
                    next @ Some(b'\n' | b'\r') if next == Some(&b'\n') || b.get(i + 2) == Some(&b'\n') => {
                        // A line continuation adds no character and skips the white space that starts
                        // the next line. Rust reads CRLF as LF, so a `\` before CRLF continues too.
                        i += usize::from(next == Some(&b'\r'));
                        *line += 1;
                        while let Some(&w @ (b' ' | b'\t' | b'\n' | b'\r')) = b.get(i + 2) {
                            *line += usize::from(w == b'\n');
                            i += 1;
                        }
                    }
                    _ => text.push(b' '),
                }
                i += 2;
            }
            _ => {
                *line += usize::from(c == b'\n');
                text.push(c);
                i += 1;
            }
        }
    }
    (String::from_utf8_lossy(&text).into_owned(), (i + 1).min(b.len()))
}

/// The white space characters Rust accepts that `u8::is_ascii_whitespace` does not: U+000B, U+0085,
/// U+200E, U+200F, U+2028 and U+2029.
const OTHER_SPACES: [&[u8]; 6] =
    [b"\x0B", "\u{85}".as_bytes(), "\u{200E}".as_bytes(), "\u{200F}".as_bytes(), "\u{2028}".as_bytes(), "\u{2029}".as_bytes()];

/// The length of the character at `i` when it is one of `OTHER_SPACES`, or 0.
fn other_space(b: &[u8], i: usize) -> usize {
    let rest = b.get(i..).unwrap_or_default();
    OTHER_SPACES.iter().find(|space| rest.starts_with(space)).map_or(0, |space| space.len())
}

/// Whether the byte at `i` is part of a name: an ASCII letter, digit or `_`, or a non-ASCII byte
/// that does not start white space.
fn name_byte_at(b: &[u8], i: usize) -> bool {
    b.get(i).is_some_and(|x| x.is_ascii_alphanumeric() || *x == b'_' || (!x.is_ascii() && other_space(b, i) == 0))
}

/// Whether the byte before `i` is part of a name, as `name_byte_at` reads it.
fn name_byte_before(b: &[u8], i: usize) -> bool {
    let before = b.get(..i).unwrap_or_default();
    before.last().is_some_and(|x| x.is_ascii_alphanumeric() || *x == b'_' || !x.is_ascii())
        && !OTHER_SPACES.iter().any(|space| before.ends_with(space))
}

/// Whether the `.` at `i` belongs to a float such as `1.`, `1_.` or `1.5`. The `.` of a range
/// (`1..2`) or before a name (`t.0.len()`) does not.
fn ends_float(b: &[u8], i: usize) -> bool {
    i.checked_sub(1).and_then(|j| b.get(j)).is_some_and(|x| x.is_ascii_digit() || *x == b'_')
        && b.get(i + 1) != Some(&b'.')
        && (!name_byte_at(b, i + 1) || b.get(i + 1).is_some_and(u8::is_ascii_digit))
}

/// Whether `word` is a keyword that an operand, a type or a pattern follows, so a `<` after it opens
/// a qualified path.
fn precedes_operand(word: &[u8]) -> bool {
    matches!(
        word,
        b"as"
            | b"async"
            | b"break"
            | b"const"
            | b"dyn"
            | b"else"
            | b"for"
            | b"if"
            | b"impl"
            | b"in"
            | b"let"
            | b"loop"
            | b"match"
            | b"move"
            | b"mut"
            | b"return"
            | b"unsafe"
            | b"while"
            | b"yield"
    )
}

/// The index of the `<` that opens a generic parameter list after the keyword `word`, which ends at
/// `i`: right after `impl` or `for`, or after the name that follows `fn`, `struct`, `enum`, `union`,
/// `trait` or `type`.
fn generics_after(b: &[u8], i: usize, word: &[u8]) -> Option<usize> {
    let mut j = skip_trivia(b, i);
    match word {
        b"impl" | b"for" => {}
        b"fn" | b"struct" | b"enum" | b"union" | b"trait" | b"type" => {
            // The name can be a raw identifier, or a variable such as `$name` in a macro.
            if b.get(j..)?.starts_with(b"r#") {
                j += 2;
            } else if b.get(j) == Some(&b'$') {
                j += 1;
            }
            let name = j;
            while name_byte_at(b, j) {
                j += 1;
            }
            if j == name {
                return None;
            }
            j = skip_trivia(b, j);
        }
        _ => return None,
    }
    (b.get(j) == Some(&b'<')).then_some(j)
}

/// The first byte at or after `i` that is not white space or in a comment.
fn next_code_byte(b: &[u8], i: usize) -> Option<u8> {
    b.get(skip_trivia(b, i)).copied()
}

/// The index of the first byte at or after `i` that is not white space or in a comment, or the
/// length of `b`.
fn skip_trivia(b: &[u8], mut i: usize) -> usize {
    loop {
        let Some(rest) = b.get(i..) else {
            return b.len();
        };
        if rest.first().is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        } else if other_space(b, i) > 0 {
            i += other_space(b, i);
        } else if rest.starts_with(b"//") {
            i = b.iter().skip(i).position(|&x| x == b'\n').map_or(b.len(), |n| i + n);
        } else if rest.starts_with(b"/*") {
            // Block comments nest.
            let mut nest = 0usize;
            while let Some(rest) = b.get(i..).filter(|rest| !rest.is_empty()) {
                if rest.starts_with(b"/*") {
                    nest += 1;
                    i += 2;
                } else if rest.starts_with(b"*/") {
                    nest = nest.saturating_sub(1);
                    i += 2;
                    if nest == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        } else {
            return i;
        }
    }
}

/// When the `#` at `i` starts an attribute, with any white space and comments before its `[`:
/// whether it is an inner attribute (`#![…]`).
fn attribute_start(b: &[u8], i: usize) -> Option<bool> {
    let j = skip_trivia(b, i + 1);
    match b.get(j) {
        Some(b'[') => Some(false),
        Some(b'!') if b.get(skip_trivia(b, j + 1)) == Some(&b'[') => Some(true),
        _ => None,
    }
}

/// When the `#` at `i` starts `#[cfg(test)]` or `#![cfg(test)]`, with any white space and comments
/// between its tokens, one optional comma after `test`, and `cfg` and `test` each spelled plainly or
/// as a raw identifier: whether it is the inner form, and the index after its `]`.
fn test_attribute(b: &[u8], i: usize) -> Option<(bool, usize)> {
    let mut j = skip_trivia(b, i + 1);
    let inner = b.get(j) == Some(&b'!');
    if inner {
        j = skip_trivia(b, j + 1);
    }
    let tokens: [&[u8]; 6] = [b"[", b"cfg", b"(", b"test", b")", b"]"];
    for (n, token) in tokens.iter().enumerate() {
        // `cfg` and `test` may be spelled as raw identifiers, `r#cfg` and `r#test`.
        if token.first().is_some_and(u8::is_ascii_alphabetic) && b.get(j..)?.starts_with(b"r#") {
            j += 2;
        }
        if !b.get(j..)?.starts_with(token) {
            return None;
        }
        j += token.len();
        if token.first().is_some_and(u8::is_ascii_alphabetic) && b.get(j).is_some_and(|x| x.is_ascii_alphanumeric() || *x == b'_') {
            return None;
        }
        if n + 1 < tokens.len() {
            j = skip_trivia(b, j);
            // A `cfg` list may end with one comma, as in `cfg(test,)`.
            if *token == b"test" && b.get(j) == Some(&b',') {
                j = skip_trivia(b, j + 1);
            }
        }
    }
    Some((inner, j))
}

/// The text of a block doc comment without the `*` that starts each of its lines. The first line does
/// not need one, and lines of white space at the start and the end do not count. The stars go only when
/// each other line has one at the same column with only spaces and tabs before it, so a Markdown list
/// below unstarred text keeps its bullets. The lines keep their numbers.
fn without_stars(text: &str) -> String {
    let mut lines: Vec<&str> = text.lines().collect();
    let written = |line: &&str| !line.trim().is_empty();
    let below = lines.get_mut(1..).unwrap_or_default();
    let (Some(first), Some(last)) = (below.iter().position(written), below.iter().rposition(written)) else {
        return text.to_owned();
    };
    let below = below.get_mut(first..=last).unwrap_or_default();
    let column = |line: &str| line.find(|c: char| !matches!(c, ' ' | '\t')).filter(|&at| line.as_bytes().get(at) == Some(&b'*'));
    let Some(at) = below.first().and_then(|line| column(line)) else {
        return text.to_owned();
    };
    if below.iter().any(|line| column(line) != Some(at)) {
        return text.to_owned();
    }
    for line in below {
        *line = line.get(at + 1..).unwrap_or_default();
    }
    lines.join("\n")
}

/// The last answer of [`reaches_arm_arrow`]: the index its scan started at, the index it stopped at,
/// the bracket level (the brace depth and the `(` and `[` nesting) of both, and the answer.
///
/// The answer is the same from each block between the two indexes at that level, so the scan of an arm
/// with many blocks reads the code after them once.
#[derive(Debug, Default)]
struct Lookahead {
    last: Option<(usize, usize, (usize, usize), bool)>,
}

impl Lookahead {
    /// [`reaches_arm_arrow`] from `i`, just after a block at the bracket level `level`.
    fn reaches_arm_arrow(&mut self, src: &str, i: usize, level: (usize, usize)) -> bool {
        if let Some((_, _, _, reaches)) = self.last.filter(|&(start, end, at, _)| at == level && (start..=end).contains(&i)) {
            return reaches;
        }
        let (reaches, end) = reaches_arm_arrow(src, i);
        self.last = Some((i, end, level, reaches));
        reaches
    }
}

/// Whether the code from `i`, just after a block, reaches a match arm's `=>` before a `,`, a `;`, an
/// attribute or the end of the enclosing brackets, and the index where the search stops: at that
/// token or bracket, or at the end of `src`. Brackets opened after `i`, strings, raw strings,
/// char literals and comments are skipped. A block in a guard (`n if { n == 0 } => …`) is followed
/// by such a `=>`. A `,` inside generic arguments does not end the search. A `<` opens generic
/// arguments after `::`, where no operand comes before it (the qualified path
/// `<S as T<u8, u16>>::OK`), and inside other generic arguments at their own bracket depth; any other
/// `<` is a comparison or a shift.
fn reaches_arm_arrow(src: &str, mut i: usize) -> (bool, usize) {
    let b = src.as_bytes();
    // The open brackets, and for each open `<` of generic arguments, innermost last, the bracket
    // depth it opened at.
    let (mut nest, mut angles) = (0usize, Vec::<usize>::new());
    // Whether the last token ends an operand. The search starts after a block.
    let mut operand = true;
    loop {
        i = skip_trivia(b, i);
        let Some(&c) = b.get(i) else {
            return (false, i);
        };
        match c {
            b'(' | b'[' | b'{' => {
                nest += 1;
                operand = false;
                i += 1;
            }
            b')' | b']' | b'}' => {
                if nest == 0 {
                    return (false, i);
                }
                nest -= 1;
                // A `<` left open inside the brackets closes with them.
                angles.retain(|&level| level <= nest);
                operand = true;
                i += 1;
            }
            b',' if nest == 0 && angles.is_empty() => return (false, i),
            b';' | b'#' if nest == 0 => return (false, i),
            b'=' if nest == 0 && angles.is_empty() && b.get(i + 1) == Some(&b'>') => return (true, i),
            b':' if b.get(i + 1) == Some(&b':') => {
                i += 2;
                operand = false;
                let next = skip_trivia(b, i);
                if b.get(next) == Some(&b'<') {
                    angles.push(nest);
                    i = next + 1;
                }
            }
            // Inside generic arguments, a `<` at their own depth opens nested ones. A `<` inside a
            // block or parentheses in them, as in `::<{ 1 << 2 }>`, is an operator unless it starts
            // a qualified path there.
            b'<' if angles.last() == Some(&nest) || !operand => {
                angles.push(nest);
                i += 1;
            }
            b'<' => {
                // A comparison or a shift: `<`, `<=`, `<<` and `<<=`.
                i += 1 + usize::from(matches!(b.get(i + 1), Some(b'<' | b'=')));
                operand = false;
            }
            // The `>` of `->` and `=>` closes nothing.
            b'>' if angles.last() == Some(&nest) && !matches!(i.checked_sub(1).and_then(|j| b.get(j)), Some(b'-' | b'=')) => {
                angles.pop();
                operand = true;
                i += 1;
            }
            b'"' => {
                let mut line = 0;
                i = quoted(b, i + 1, &mut line).1;
                operand = true;
            }
            b'\'' => {
                i = after_quote(src, i);
                operand = true;
            }
            b'.' => {
                operand = ends_float(b, i);
                i += 1;
            }
            // The whole name is read at once, so `πif` does not end in the keyword `if`.
            c if name_byte_at(b, i) && !c.is_ascii_digit() => {
                let start = i;
                while name_byte_at(b, i) {
                    i += 1;
                }
                // A raw string (`r"…"`, `r#"…"#`, `br"…"`, `cr"…"`) is skipped whole, and so is a raw
                // identifier such as `r#type`, so the `#` does not read as an attribute.
                let hashes = b.iter().skip(i).take_while(|&&h| h == b'#').count();
                let word = b.get(start..i);
                operand = true;
                if word == Some(b"r") && hashes == 1 && name_byte_at(b, i + 1) && !b.get(i + 1).is_some_and(u8::is_ascii_digit) {
                    i += 1;
                    while name_byte_at(b, i) {
                        i += 1;
                    }
                } else if matches!(word, Some(b"r" | b"br" | b"cr")) && b.get(i + hashes) == Some(&b'"') {
                    let close: Vec<u8> = std::iter::once(b'"').chain(std::iter::repeat_n(b'#', hashes)).collect();
                    let body = i + hashes + 1;
                    i = (body..b.len()).find(|&j| b.get(j..).is_some_and(|rest| rest.starts_with(&close))).map_or(b.len(), |end| end + close.len());
                } else {
                    operand = !word.is_some_and(precedes_operand);
                }
            }
            _ => {
                // A digit ends an operand, and so does a `?` after one.
                operand = c.is_ascii_digit() || (c == b'?' && operand);
                i += 1;
            }
        }
    }
}

/// The index after the char literal (`'x'`, `'\n'`, `'\u{…}'`) that starts at `i`, or after the quote
/// of a lifetime or a label.
fn after_quote(src: &str, i: usize) -> usize {
    let b = src.as_bytes();
    if b.get(i + 1) == Some(&b'\\') {
        return b.iter().skip(i + 3).position(|&c| c == b'\'').map_or(b.len(), |n| i + 3 + n + 1);
    }
    match src.get(i + 1..).and_then(|rest| rest.chars().next()) {
        Some(c) if b.get(i + 1 + c.len_utf8()) == Some(&b'\'') => i + 2 + c.len_utf8(),
        _ => i + 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A table with one icon and the license file its License cell names.
    const MD: &str =
        "| Path | License | Source |\n|------|---------|--------|\n| `assets/icon.svg` | All rights reserved, see `assets/LICENSE.txt` | blamejs |\n";

    fn owned(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|p| (*p).to_owned()).collect()
    }

    /// How many of `problems` hold `word`.
    fn naming(problems: &[String], word: &str) -> usize {
        problems.iter().filter(|p| p.contains(word)).count()
    }

    #[test]
    fn a_binary_file_needs_a_row_like_an_asset() {
        let files =
            owned(&["assets/icon.svg", "assets/LICENSE.txt", "crates/x/fixtures/frame.bin", "crates/x/fixtures/notes.txt", "data.bin", "blob"]);
        let binary = owned(&["crates/x/fixtures/frame.bin", "data.bin", "blob"]);
        let (count, problems) = check_assets(&files, &binary, MD, |_| true).unwrap();
        assert_eq!(count, 3, "the icon and the two binary files with a folder or an extension");
        for path in ["`crates/x/fixtures/frame.bin`", "`data.bin`", "`blob`"] {
            assert_eq!(naming(&problems, path), 1, "{path} in {problems:#?}");
        }
        assert_eq!(problems.len(), 3, "a text file beside a binary one needs no row: {problems:#?}");
        let rows = format!(
            "{MD}| `crates/x/fixtures/frame.bin` | MIT OR Apache-2.0 | written for the tests |\n| `data.bin` | MIT OR Apache-2.0 | written for the tests |\n"
        );
        let (_, problems) = check_assets(&files, &binary, &rows, |_| true).unwrap();
        assert_eq!(problems.len(), 1, "{problems:#?}");
        assert_eq!(naming(&problems, "`blob`"), 1, "{problems:#?}");
    }

    #[test]
    fn a_license_file_in_a_row_must_exist() {
        let files = owned(&["assets/icon.svg"]);
        let (_, missing) = check_assets(&files, &[], MD, |p| p != "assets/LICENSE.txt").unwrap();
        assert_eq!(missing.len(), 1, "{missing:#?}");
        assert_eq!(naming(&missing, "`assets/LICENSE.txt`"), 1, "{missing:#?}");
        let (_, present) = check_assets(&files, &[], MD, |_| true).unwrap();
        assert!(present.is_empty(), "{present:#?}");
    }

    /// A folder in the system temporary folder, removed when the value is dropped.
    struct TempDir(std::path::PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn reads_files_on_disk() {
        let dir = TempDir(std::env::temp_dir().join(format!("xtask-scan-{}-reads-files-on-disk", std::process::id())));
        let root = dir.0.clone();
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a")).unwrap();
        let mut early = vec![b'x'; 100];
        early.push(0);
        let mut late = vec![b'x'; BINARY_PROBE_BYTES];
        late.push(0);
        std::fs::write(root.join("a/text.txt"), "plain text\n").unwrap();
        std::fs::write(root.join("a/early.dat"), &early).unwrap();
        std::fs::write(root.join("a/late.dat"), &late).unwrap();
        let binary = |path: &str| is_binary(&head(&root, path).unwrap());
        let found = (binary("a/text.txt"), binary("a/early.dat"), binary("a/late.dat"));
        let text = read_text(&root, "a/text.txt", 64);
        let skipped = read_text(&root, "a/early.dat", MAX_TEXT_BYTES);
        let large_binary = read_text(&root, "a/early.dat", 50);
        let too_large = read_text(&root, "a/text.txt", 4);
        let files = (regular_file(&root, "a/text.txt"), regular_file(&root, "a"), regular_file(&root, "a/missing.txt"));
        let listed: BTreeSet<&str> = ["a/text.txt", "a/missing.txt"].into_iter().collect();
        let licenses =
            (license_file(&listed, &root, "a/text.txt"), license_file(&listed, &root, "a/early.dat"), license_file(&listed, &root, "a/missing.txt"));
        let documents = (document(&listed, &root, "a/text.txt"), document(&listed, &root, "a/early.dat"));
        #[cfg(unix)]
        let link = {
            std::os::unix::fs::symlink(root.join("a"), root.join("b")).unwrap();
            let through = document(&["b/text.txt"].into_iter().collect(), &root, "b/text.txt");
            (regular_file(&root, "b/text.txt"), regular_file(&root, "b"), through.is_ok())
        };
        drop(dir);
        assert!(!root.exists(), "the test folder is removed");
        assert_eq!(found, (false, true, false), "only a NUL byte within the probe makes a file binary");
        assert_eq!(licenses, (true, false, false), "a license file is a listed file that exists on disk");
        assert_eq!(text.unwrap().as_deref(), Some("plain text\n"));
        assert_eq!(skipped.unwrap(), None, "a binary file is not read as text");
        assert_eq!(large_binary.unwrap(), None, "a binary file larger than the limit is passed over, not an error");
        assert!(too_large.unwrap_err().contains("larger than 4 bytes"));
        assert_eq!(files, (true, false, false), "a folder and a missing path are not license files");
        assert_eq!(documents.0.unwrap(), "plain text\n");
        assert!(documents.1.is_err(), "the attribution document must be a listed file");
        #[cfg(unix)]
        assert_eq!(link, (false, false, false), "a path through a symbolic link is not a license file or an attribution document");
    }

    #[test]
    fn utf16_text_with_a_byte_order_mark_is_not_read() {
        let dir = TempDir(std::env::temp_dir().join(format!("xtask-scan-{}-utf16", std::process::id())));
        let root = dir.0.clone();
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // `文` (U+6587) repeated holds no NUL byte in either byte order.
        let little: Vec<u8> = [0xFF, 0xFE].into_iter().chain([0x87, 0x65].repeat(16)).collect();
        let big: Vec<u8> = [0xFE, 0xFF].into_iter().chain([0x65, 0x87].repeat(16)).collect();
        std::fs::write(root.join("le.txt"), &little).unwrap();
        std::fs::write(root.join("be.txt"), &big).unwrap();
        std::fs::write(root.join("utf8.txt"), "\u{FEFF}plain text\n").unwrap();
        let read = (read_text(&root, "le.txt", 8), read_text(&root, "be.txt", 8), read_text(&root, "utf8.txt", 64));
        drop(dir);
        assert_eq!(read.0.unwrap(), None, "UTF-16LE larger than the limit is passed over, not an error");
        assert_eq!(read.1.unwrap(), None, "and so is UTF-16BE");
        assert_eq!(read.2.unwrap().as_deref(), Some("\u{FEFF}plain text\n"), "a UTF-8 byte order mark leaves the file text");
    }

    #[test]
    fn names_match_whole_words_in_any_case() {
        assert_eq!(names_in("Import from the ITERM2 folder"), ["iterm2"]);
        assert_eq!(names_in("see iterm2.com or iTerm.app"), ["iterm", "iterm2"]);
        assert_eq!(names_in("Windows Terminal profiles"), ["windows terminal"]);
        assert!(names_in("weztermish alacritty_terminal ghostty2 éwezterm tabbycat").is_empty());
        assert!(names_in("a Windows terminal-like window, in a windowsterminal").contains(&"windows terminal"));
        assert_eq!(names_in("GNOME \t Terminal\nand Windows\n  Terminal"), ["gnome terminal", "windows terminal"]);
        assert_eq!(names_in("Konsole, MobaXterm, PuTTY, SecureCRT, Tilix, Guake or the Terminal.app bundle").len(), 7);
    }

    fn rust(src: &str) -> Vec<(usize, &'static str)> {
        scan("crates/x/src/lib.rs", Kind::Rust, src).into_iter().map(|h| (h.line, h.name)).collect()
    }

    #[test]
    fn reads_rust_string_literals_outside_comments_and_test_code() {
        let src = r##"// A comment: "Ghostty"
/// A doc comment: "WezTerm"
/* A block /* "nested" */ comment: "Zellij" */
fn f() -> &'static str { let q = '"'; let e = '\''; let s = "Ported from Alacritty"; "iTerm" }
const RAW: &str = r#"raw "Tabby" text"#;
const BYTES: &[u8] = b"Termius keys";
const ESCAPED: &str = "first\nwezterm";
#[cfg(test)]
mod tests {
    fn t() { let a = "Ghostty"; if true { let b = "cmux"; } }
}
#[cfg(test)]
mod other;
const MULTI: &str = "a line
then Zellij";
#[cfg(test)]
const PROFILE: &str = "Ghostty";
#[cfg(test)]
const PROFILES: [&str; 2] = ["WezTerm", "Tabby"];
const AFTER: &str = "cmux";
"##;
        assert_eq!(
            rust(src),
            [(2, "wezterm"), (4, "alacritty"), (4, "iterm"), (5, "tabby"), (6, "termius"), (7, "wezterm"), (14, "zellij"), (20, "cmux")]
        );
        assert!(rust("#![cfg(test)]\nconst A: &str = \"Ghostty\";\n").is_empty(), "a file under #![cfg(test)] is test code");
        let docs = "//! Crate docs: Konsole\n//// Not a doc comment: Ghostty\n/** Block docs: Tilix */\n/*! Inner: Guake */\n/**/ const A: u8 = 0;\n";
        assert_eq!(rust(docs), [(1, "konsole"), (3, "tilix"), (4, "guake")]);
        let wrapped = "/// Imports Windows\n/// Terminal profiles.\n#[derive(Debug)]\n#[error(\"Ghostty\")]\nstruct A;\n";
        assert_eq!(rust(wrapped), [(1, "windows terminal"), (4, "ghostty")], "consecutive doc lines read as one text");
        assert_eq!(rust("//! Imports Windows\n//! Terminal profiles.\n"), [(1, "windows terminal")], "and so do inner doc lines");
        let test_docs =
            "/// Reads Ghostty fixtures.\n#[derive(Debug)]\n#[cfg(test)]\nstruct F;\n/** Konsole */\n#[cfg(test)]\nfn g() {}\n/// Tilix\nfn h() {}\n";
        assert_eq!(rust(test_docs), [(8, "tilix")], "the doc comments of a test item are test code");
        let continued = "const A: &str = \"a Windows \\\n        Terminal tab\";\n";
        assert_eq!(rust(continued), [(1, "windows terminal")], "a line continuation skips the next line's indent");
        let joined = "const A: &str = \"Windows\\\n    Terminal\";\nconst B: &str = \"Wez\\\n    Term\";\n";
        assert_eq!(rust(joined), [(3, "wezterm")], "a line continuation adds no character");
    }

    #[test]
    fn the_attributes_of_a_test_item_are_test_code() {
        let src =
            "#[doc = \"Ghostty\"]\n#[cfg(test)]\nstruct Helper;\n#[error(\"Konsole\")]\n#[cfg(test)]\nfn g() {}\n#[error(\"Tilix\")]\nstruct A;\n";
        assert_eq!(rust(src), [(7, "tilix")]);
        let same_line = "/// Docs\n#[error(\"Ghostty\")] /// more docs\nstruct A;\n";
        assert_eq!(rust(same_line), [(2, "ghostty")], "a doc comment after an attribute string does not join it");
        let inner = "#![doc = \"Ghostty\"]\n#[cfg(test)]\nmod tests {}\n";
        assert_eq!(rust(inner), [(1, "ghostty")], "an inner attribute belongs to the module that holds it");
        let nested = "#[doc = concat!(\"Ghostty\", stringify!(#[cfg(test)]))]\nstruct A;\n";
        assert_eq!(rust(nested), [(1, "ghostty")]);
    }

    #[test]
    fn a_test_attribute_may_hold_comments_and_white_space() {
        let outer = "#[cfg(test /* fixtures only */)]\nconst A: &str = \"Ghostty\";\n# [ cfg ( // note\n test ) ]\nfn f() -> &'static str { \"Konsole\" }\nconst B: &str = \"Tilix\";\n";
        assert_eq!(rust(outer), [(6, "tilix")]);
        assert!(rust("#![cfg(/* only */ test)]\nconst A: &str = \"Ghostty\";\n").is_empty(), "and so may an inner one");
        assert_eq!(rust("#[cfg(tests)]\nconst A: &str = \"Ghostty\";\n"), [(2, "ghostty")], "only the `test` flag marks test code");
        let in_macro = "m!(#![cfg(test)]);\nconst A: &str = \"Ghostty\";\n";
        assert_eq!(rust(in_macro), [(2, "ghostty")], "an inner test attribute inside a macro call does not cover the file");
        let marked = "#[cfg(test /* brand-ok */)] fn g() {} const N: &str = \"iTerm2\";\n";
        assert!(rust(marked).is_empty(), "a comment inside the attribute can hold the marker");
        let shared = "const V: [&str; 2] = [#[cfg(test)] \"a\", \"iTerm2\"]; // brand-ok\n";
        assert_eq!(rust(shared), [(1, "iterm2")], "a string in test code counts toward the literals on its line");
    }

    #[test]
    fn an_inner_test_attribute_covers_the_item_that_holds_it() {
        for src in [
            "mod m { #![cfg(test)] const A: &str = \"Ghostty\"; }\nconst B: &str = \"Tilix\";\n",
            "mod m { #![allow(unused)] #![cfg(test)] fn f() { g({ \"Ghostty\" }) } const A: &str = \"Konsole\"; }\nconst B: &str = \"Tilix\";\n",
            "/// Reads Ghostty.\n#[doc = \"Konsole\"]\nmod m {\n//! Wraps Guake.\n#![cfg(test)]\n}\nconst B: &str = \"Tilix\";\n",
            "fn f(a: [u8; { \"Konsole\".len() }]) -> u8 { #![cfg(test)] g(\"Ghostty\") }\nconst B: &str = \"Tilix\";\n",
            "impl T<{ \"Konsole\".len() }, u8> for S { #![cfg(test)] const A: &str = \"Ghostty\"; }\nconst B: &str = \"Tilix\";\n",
            "mod a { mod m { #![cfg(test)] const A: &str = \"Ghostty\"; }\nconst B: &str = \"Tilix\"; }\n",
        ] {
            assert_eq!(rust(src), [(src.lines().count(), "tilix")], "{src}");
        }
        for src in [
            "//! Tilix\nmod m { #![cfg(test)] }\n",
            "const A: &str = \"Tilix\"; mod m { #![cfg(test)] }\n",
            "fn f() { g(\"Tilix\") } mod m { #![cfg(test)] }\n",
            "mod a { /*! Tilix */ mod m { #![cfg(test)] } }\n",
            "mod a { #![doc = \"Tilix\"] mod m { #![cfg(test)] } }\n",
            "mod a { #![doc = r\"Tilix\"] mod m { #![cfg(test)] } }\n",
            "m! { #![cfg(test)] const A: &str = \"Tilix\"; }\n",
        ] {
            assert_eq!(rust(src), [(1, "tilix")], "the text before the item, or in a macro call, is not test code: {src}");
        }
        let shared = "mod m { #![cfg(test)] const A: &str = \"a\"; } const B: &str = \"iTerm2\"; // brand-ok\n";
        assert_eq!(rust(shared), [(1, "iterm2")], "a string in it counts toward the literals on its line");
        let above = "#[doc = \"a\"] mod m { #![cfg(test)] } const B: &str = \"iTerm2\"; // brand-ok\n";
        assert_eq!(rust(above), [(1, "iterm2")], "and so does a string in an attribute above it");
    }

    #[test]
    fn a_block_doc_comment_reads_without_its_stars() {
        assert_eq!(rust("/**\n * Imports Windows\n * Terminal profiles.\n */\nstruct A;\n"), [(2, "windows terminal")]);
        assert_eq!(rust("/*! Imports Windows\r\n  * Terminal profiles. */\r\n"), [(1, "windows terminal")], "an inner one with CRLF line breaks");
        assert!(rust("/**\n * Imports from Windows\n *\n * Terminal profiles\n */\nstruct A;\n").is_empty(), "an empty line ends the match");
        assert!(rust("/// Imports from Windows\n///\n/// Terminal profiles\nstruct A;\n").is_empty(), "and so it does between `///` lines");
        let list = "/**\nRuns on:\n* Windows\n* Terminal servers\n*/\nstruct A;\n";
        assert!(rust(list).is_empty(), "the bullets of a list below unstarred text stay");
        assert!(rust("/**\n   * Windows\n * A Terminal\n */\nstruct A;\n").is_empty(), "and so do stars at different columns");
    }

    #[test]
    fn a_long_test_arm_is_scanned_for_its_end_once() {
        let src = "{ true } && { true } && { true } => 0";
        let blocks: Vec<usize> = src.match_indices('}').map(|(i, _)| i + 1).collect();
        let mut lookahead = Lookahead::default();
        assert!(blocks.iter().all(|&i| lookahead.reaches_arm_arrow(src, i, (1, 0))));
        assert_eq!(lookahead.last.map(|(start, ..)| start), blocks.first().copied(), "the first scan answers for the blocks after it");
        let arrow = src.find("=>").unwrap();
        assert!(!lookahead.reaches_arm_arrow(src, arrow + 2, (1, 0)), "the code after the arrow is a new scan");
        lookahead.reaches_arm_arrow(src, blocks[0], (1, 0));
        lookahead.reaches_arm_arrow(src, blocks[1], (2, 0));
        assert_eq!(lookahead.last.map(|(start, ..)| start), Some(blocks[1]), "and so is a block at another bracket level");
    }

    #[test]
    fn a_failed_check_keeps_a_bounded_list_of_names() {
        let long = format!("const A: &str = \"Ghostty {}\";\n", "x".repeat(4 * MAX_CONTEXT_CHARS));
        let found = scan("a.rs", Kind::Rust, &long);
        assert_eq!(found[0].context.chars().count(), MAX_CONTEXT_CHARS + 1, "the text is cut and ends with `…`");
        let mut hits = Hits::default();
        for _ in 0..MAX_LISTED_HITS + 2 {
            hits.add(found.clone());
        }
        assert_eq!((hits.listed.len(), hits.count), (MAX_LISTED_HITS, MAX_LISTED_HITS + 2));
        assert_eq!(hits.lines().last().map(String::as_str), Some("and 2 more"));
    }

    #[test]
    fn a_rust_string_reads_its_numeric_escapes() {
        assert_eq!(rust("const A: &str = \"Windows\\x20Terminal\";\n"), [(1, "windows terminal")]);
        assert!(rust("const A: &str = \"Ghostty\\u{41}\";\n").is_empty(), "the escape is a letter that continues the word");
        assert_eq!(rust("const A: &str = \"Gh\\u{6F}stty\";\n"), [(1, "ghostty")]);
        assert_eq!(rust("const A: &str = \"Wez\\u{5_4}erm\";\n"), [(1, "wezterm")], "a Unicode escape may hold underscores");
        assert_eq!(rust("const A: &str = \"x\\ttabby\\n\";\n"), [(1, "tabby")]);
        assert_eq!(rust("const A: &str = \"Gh\\u{6________________F}stty\";\n"), [(1, "ghostty")]);
        assert!(rust("const A: &CStr = c\"Windows\\xC3\\xA9Terminal\";\n").is_empty(), "escaped UTF-8 bytes decode together");
        assert!(rust("const A: &[u8] = b\"Windows\\xFFTerminal\";\n").is_empty(), "a byte that is not UTF-8 is not white space");
        let styled = scan("a.rs", Kind::Rust, "const A: &str = \"\\x1b[1m Ghostty\";\n");
        let shown: Vec<String> = styled.iter().map(ToString::to_string).collect();
        assert_eq!(shown, ["a.rs:1: `ghostty` in \" [1m Ghostty\""], "a control character prints as a space");
    }

    #[test]
    fn a_rust_string_reads_nul_and_crlf_continuations() {
        assert!(rust("const A: &str = \"Windows\\0Terminal\";\n").is_empty(), "`\\0` is a NUL, not white space");
        let crlf = "const A: &str = \"Wez\\\r\n    Term\";\r\nconst B: &str = \"Tilix\";\r\n";
        assert_eq!(rust(crlf), [(1, "wezterm"), (3, "tilix")], "a `\\` before CRLF continues the line as before LF");
    }

    #[test]
    fn a_test_if_keeps_its_else_branches() {
        let statement = "fn f() { #[cfg(test)] if true { } else { let _ = \"Ghostty\"; } }\nconst B: &str = \"Tilix\";\n";
        assert_eq!(rust(statement), [(2, "tilix")]);
        let chain =
            "fn f(a: bool, b: bool) { #[cfg(test)] if a { } else if b { let _ = \"Ghostty\"; } else { let _ = \"Konsole\"; } let _ = \"Tilix\"; }\n";
        assert_eq!(rust(chain), [(1, "tilix")], "an `else if` chain stays test code to its last block");
        let arm = "fn f(k: bool) -> &'static str { match k { #[cfg(test)] true => if k { \"fixture\" } else { \"Ghostty\" }, _ => \"Tilix\" } }\n";
        assert_eq!(rust(arm), [(1, "tilix")], "a test arm ends at its `,`, after its `else`");
        let after = "#[cfg(test)]\nfn g() {}\nfn h(x: bool) -> &'static str { if x { \"\" } else { \"Konsole\" } }\n";
        assert_eq!(rust(after), [(3, "konsole")], "an `else` after the item is not part of it");
        let spaced = "fn f() { #[cfg(test)] if true { }\u{2028}else { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n";
        assert_eq!(rust(spaced), [(1, "tilix")], "Unicode whitespace before `else` keeps the `if` together");
    }

    #[test]
    fn a_test_block_keeps_the_method_calls_after_it() {
        for src in [
            "fn f(n: u8) -> &'static str { match n { #[cfg(test)] 0 => { Some(\"\") }.unwrap_or(\"Ghostty\"), _ => \"Tilix\" } }\n",
            "fn f(n: u8) -> Option<&'static str> { match n { #[cfg(test)] 0 => { g() }?.get(\"Ghostty\"), _ => Some(\"Tilix\") } }\n",
            "fn f(n: u8) -> &'static str { match n { #[cfg(test)] 0 => { (\"\", 1) }.0.trim_matches('x').get(\"Ghostty\"), _ => \"Tilix\" } }\n",
            "fn f(k: bool) -> &'static str { match k { #[cfg(test)] true => if k { \"a\" } else { \"b\" }.trim_end_matches(\"Ghostty\"), _ => \"Tilix\" } }\n",
            "fn f(n: u8) -> &'static str { match n { #[cfg(test)] 0 => { \"\" } /* c */ .trim_matches(\"Ghostty\"), _ => \"Tilix\" } }\n",
        ] {
            assert_eq!(rust(src), [(1, "tilix")], "{src}");
        }
        let range = "fn f(n: u8) -> &'static str { match n { #[cfg(test)] 0 => { \"\" } ..=5 => \"Ghostty\", _ => \"Tilix\" } }\n";
        assert_eq!(rust(range), [(1, "ghostty"), (1, "tilix")], "a range pattern after the block starts the next arm");
    }

    #[test]
    fn a_test_arm_keeps_the_operators_after_a_block() {
        for src in [
            "fn f(n: u8) -> bool { match n { #[cfg(test)] 0 => &{ true } == &\"Ghostty\".is_empty(), _ => \"Tilix\".is_empty() } }\n",
            "fn f(n: u8) -> bool { match n { #[cfg(test)] 0 => !{ false } && \"Ghostty\".is_empty(), _ => \"Tilix\".is_empty() } }\n",
            "fn f(n: u8) -> i32 { match n { #[cfg(test)] 0 => -{ 1 } - i32::from(\"Ghostty\".is_empty()), _ => i32::from(\"Tilix\".is_empty()) } }\n",
            "fn f(n: u8) -> bool { match n { #[cfg(test)] 0 => -{ 1 } < i32::from(\"Ghostty\".is_empty()), _ => \"Tilix\".is_empty() } }\n",
            "fn f(n: u8) -> bool { match n { _ => \"Tilix\".is_empty(), #[cfg(test)] 0 => &{ true } == &\"Ghostty\".is_empty() } }\n",
        ] {
            assert_eq!(rust(src), [(1, "tilix")], "{src}");
        }
        for src in [
            "fn f(n: i8) -> &'static str { match n { #[cfg(test)] 0 => { \"\" } -1 => \"Ghostty\", _ => \"Tilix\" } }\n",
            "fn f(n: u8) -> &'static str { match n { #[cfg(test)] 0 => { \"\" } 1 => \"Ghostty\", _ => \"Tilix\" } }\n",
            "fn f(n: u8) -> &'static str { match n { #[cfg(test)] 0 => { \"\" } #[allow(unused)] 1 => \"Ghostty\", _ => \"Tilix\" } }\n",
            "fn f(n: u8, k: bool) -> &'static str { match n { #[cfg(test)] 0 => if k { \"a\" } else { \"b\" } 1 => \"Ghostty\", _ => \"Tilix\" } }\n",
        ] {
            assert_eq!(rust(src), [(1, "ghostty"), (1, "tilix")], "a block-like arm needs no `,` before the next arm: {src}");
        }
        let after = "fn f(n: u8) -> bool { match n { #[cfg(test)] 0 => &{ true } == &\"Ghostty\".is_empty() } }\nconst B: &str = \"Tilix\";\n";
        assert_eq!(rust(after), [(2, "tilix")], "the `}}` that closes the match ends the arm");
    }

    #[test]
    fn a_float_with_a_trailing_dot_in_the_next_guard_ends_an_operand() {
        for float in ["1.", "1_.", "1.0"] {
            let src = format!(
                "fn f(n: u8) -> bool {{ match n {{ #[cfg(test)] 0 => {{ true }} _ if \"Ghostty\".is_empty() && {float} < 2. => true, _ => false }} }}\n"
            );
            assert_eq!(rust(&src), [(1, "ghostty")], "a `<` after `{float}` is a comparison");
        }
    }

    #[test]
    fn a_float_that_ends_in_an_underscore_and_a_dot_ends_an_operand() {
        let src = "fn f(n: f64) { #[cfg(test)] while n + 1_. < 2. { break; } let _ = \"Ghostty\"; }\n";
        assert_eq!(rust(src), [(1, "ghostty")], "a `<` after `1_.` is a comparison");
    }

    #[test]
    fn a_keyword_inside_a_longer_name_in_the_next_guard_is_part_of_the_name() {
        for name in ["πif", "ifπ", "aπif", "πifπ", "r#πif", "π"] {
            let src = format!(
                "fn f(n: u8, {name}: u8) -> bool {{ match n {{ #[cfg(test)] 0 => {{ true }} _ if \"Ghostty\".is_empty() && {name} < 3 => true, _ => false }} }}\n"
            );
            assert_eq!(rust(&src), [(1, "ghostty")], "a `<` after `{name}` is a comparison");
        }
    }

    #[test]
    fn a_qualified_path_after_mut_keeps_its_generic_arguments() {
        let src = "fn f(n: u8) -> bool { match n { #[cfg(test)] 0 => *&mut <S<u8, u8> as T>::f(\"Konsole\"), _ => \"Ghostty\".is_empty() } }\n";
        assert_eq!(rust(src), [(1, "ghostty")], "a `<` after `mut` starts a qualified path");
    }

    #[test]
    fn a_test_return_or_break_goes_on_to_its_semicolon() {
        for src in [
            "pub fn f(n: bool) -> bool { if n { #[cfg(test)] return { true } && \"Ghostty\".is_empty(); } \"Tilix\".is_empty() }\n",
            "pub fn f(n: bool) -> bool { if n { #[cfg(test)] return { true } && \"Ghostty\".is_empty(); let _ = \"Tilix\"; } false }\n",
            "pub fn f() -> bool { loop { #[cfg(test)] break { true } && \"Ghostty\".is_empty(); let _ = \"Tilix\"; } }\n",
        ] {
            assert_eq!(rust(src), [(1, "tilix")], "{src}");
        }
    }

    #[test]
    fn a_block_in_a_test_condition_does_not_end_the_statement() {
        for src in [
            "fn f() { #[cfg(test)] if { true } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
            "fn f() { #[cfg(test)] if { let enabled = true; enabled } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
            "fn f(a: bool) { #[cfg(test)] if a && { a } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
            "fn f() { #[cfg(test)] if { true } { } else { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
            "fn f() { #[cfg(test)] while { false } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
            "fn f() { #[cfg(test)] for x in { [1u8] } { let _ = (\"Ghostty\", x); } let _ = \"Tilix\"; }\n",
            "fn f() { #[cfg(test)] match { 1 } { _ => { let _ = \"Ghostty\"; } } let _ = \"Tilix\"; }\n",
            "fn f(s: S) { #[cfg(test)] if let S { a } = s { let _ = (\"Ghostty\", a); } let _ = \"Tilix\"; }\n",
            "fn f(v: Vec<S>) { #[cfg(test)] for S { a } in v { let _ = (\"Ghostty\", a); } let _ = \"Tilix\"; }\n",
            "fn f() { #[cfg(test)] for _ in 0.. { let _ = \"Ghostty\"; break; } let _ = \"Tilix\"; }\n",
            "fn f(n: u8) { #[cfg(test)] if 'a: { break 'a n > 0 } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
            "fn f() { #[cfg(test)] for _ in loop { break [1]; } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
            "fn f() { #[cfg(test)] if loop { break true } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
            "fn f() { #[cfg(test)] for _ in unsafe { [1] } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
            "fn f() { #[cfg(test)] for _ in const { [1] } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
            "fn f() { #[cfg(test)] if unsafe { true } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
            "fn f() { #[cfg(test)] while const { false } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
        ] {
            assert_eq!(rust(src), [(1, "tilix")], "{src}");
        }
        for src in [
            "fn f() { #[cfg(test)] if let | Some(_) = Some(1) {} let _ = \"Ghostty\"; }\n",
            "fn f() { #[cfg(test)] while let | Some(_) | None = g() { break; } let _ = \"Ghostty\"; }\n",
        ] {
            assert_eq!(rust(src), [(1, "ghostty")], "a leading `|` in a `let` pattern opens no closure: {src}");
        }
        let closure = "fn f() { #[cfg(test)] if let | g = |a: u8, b: u8| { a > b } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n";
        assert_eq!(rust(closure), [(1, "tilix")], "a closure after the `=` still holds its parameters");
    }

    #[test]
    fn a_match_or_if_in_a_test_condition_does_not_end_the_statement() {
        for src in [
            "fn f() { #[cfg(test)] for _ in match Some([1]) { Some(v) => v, None => [0] } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
            "fn f(a: bool) { #[cfg(test)] for _ in if a { [1] } else { [0] } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
            "fn f(a: bool, b: bool) { #[cfg(test)] for _ in if a { [1] } else if b { [2] } else { [0] } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
            "fn f(n: u8) { #[cfg(test)] if match n { 0 => true, _ => false } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
            "fn f(n: u8) { #[cfg(test)] match match n { 0 => 1, _ => 2 } { _ => { let _ = \"Ghostty\"; } } let _ = \"Tilix\"; }\n",
            "fn f(n: u8) { #[cfg(test)] while match { n } { 0 => false, _ => false } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
            "fn f(n: Option<u8>) { #[cfg(test)] if let Some(_) = match n { m => m } { let _ = \"Ghostty\"; } let _ = \"Tilix\"; }\n",
        ] {
            assert_eq!(rust(src), [(1, "tilix")], "{src}");
        }
    }

    #[test]
    fn a_comma_in_a_test_closure_parameter_list_does_not_end_the_arm() {
        let closure = "fn f(n: u8) -> fn(u8, u8) -> &'static str { match n { #[cfg(test)] 0 => |_, _| \"Ghostty\", _ => |_, _| \"ordinary\" } }\n\
                       const B: &str = \"Tilix\";\n";
        assert_eq!(rust(closure), [(2, "tilix")]);
        let moved = "fn f(n: u8) -> bool { match n { #[cfg(test)] 0 => g(move |a: u8, b: u8| a > b) && \"Ghostty\".is_empty(), _ => \"Tilix\".is_empty() } }\n";
        assert_eq!(rust(moved), [(1, "tilix")], "{moved}");
        let bare_move =
            "fn g() -> impl Fn(u8, u8) -> &'static str { match 0 { #[cfg(test)] 0 => move |_, _| \"Ghostty\", _ => |_, _| \"Tilix\" } }\n";
        assert_eq!(rust(bare_move), [(1, "tilix")], "{bare_move}");
        let returned = "fn f(n: u8) -> fn(u8, u8) -> Result<&'static str, ()> { match n { #[cfg(test)] 0 => |_, _| -> Result<&'static str, ()> { Ok(\"Ghostty\") }, _ => |_, _| Ok(\"Konsole\") } }\n";
        assert_eq!(rust(returned), [(1, "konsole")], "a `,` in a closure's return type does not end the arm");
        let spaced = "fn f(n: u8) -> fn(u8, u8) -> u8 { match n { #[cfg(test)] 0 =>\u{200E}|_, _| g(\"Ghostty\"), _ => |_, _| g(\"Konsole\") } }\n";
        assert_eq!(rust(spaced), [(1, "konsole")], "Unicode whitespace before a closure is not an operand");
        let bit_or = "fn f(a: u8, b: u8) -> u8 { match a { #[cfg(test)] 0 => a | b, _ => g(\"Ghostty\") } }\n";
        assert_eq!(rust(bit_or), [(1, "ghostty")], "a `|` after an operand is an operator");
        let logical_or = "fn f(a: bool, b: bool) -> bool { match a { #[cfg(test)] true => a || b, _ => g(\"Ghostty\") } }\n";
        assert_eq!(rust(logical_or), [(1, "ghostty")], "and so is `||`");
        let empty = "fn f(a: u8) -> fn() -> u8 { match a { #[cfg(test)] 0 => || 0, _ => g(\"Ghostty\") } }\n";
        assert_eq!(rust(empty), [(1, "ghostty")], "a closure with no parameters ends the arm at its `,`");
        let or_pattern = "fn f(a: u8) -> &'static str { match a { #[cfg(test)] | 0 | 1 => \"x\", _ => \"Ghostty\" } }\n";
        assert_eq!(rust(or_pattern), [(1, "ghostty")], "a leading `|` in a pattern does not hide the next arm");
        let single = "fn f(a: u8) -> &'static str { match a { #[cfg(test)] | 0 => \"x\", _ => \"Ghostty\" } }\n";
        assert_eq!(rust(single), [(1, "ghostty")], "nor does one before a single pattern");
        let struct_parameter =
            "fn f(n: u8) -> fn(S, u8) -> &'static str { match n { #[cfg(test)] 0 => |S { a: _ }, _| \"Ghostty\", _ => |_, _| \"Konsole\" } }\n";
        assert_eq!(rust(struct_parameter), [(1, "konsole")], "a struct pattern in a closure's parameters does not end the arm");
        let struct_pattern = "fn f(s: S) -> &'static str { match s { #[cfg(test)] | S { a: 0 } => \"x\", _ => \"Ghostty\" } }\n";
        assert_eq!(rust(struct_pattern), [(1, "ghostty")], "a struct pattern after a leading `|` does not hide the next arm");
    }

    #[test]
    fn a_test_attribute_may_end_its_list_with_a_comma() {
        let comma =
            "#[cfg(test,)]\nconst A: &str = \"Ghostty\";\n#[cfg(test /* c */ , )]\nconst B: &str = \"Konsole\";\nconst C: &str = \"Tilix\";\n";
        assert_eq!(rust(comma), [(5, "tilix")]);
        assert!(rust("#![cfg(test,)]\nconst A: &str = \"Ghostty\";\n").is_empty(), "and so may an inner one");
        assert_eq!(rust("#[cfg(test,,)]\nconst A: &str = \"Ghostty\";\n"), [(2, "ghostty")], "one comma only");
    }

    #[test]
    fn a_test_attribute_may_spell_its_names_as_raw_identifiers() {
        let raw = "#[r#cfg(test)]\nconst A: &str = \"Ghostty\";\n#[cfg(r#test)]\nconst B: &str = \"Konsole\";\nconst C: &str = \"Tilix\";\n";
        assert_eq!(rust(raw), [(5, "tilix")]);
        assert!(rust("#![r#cfg(r#test)]\nconst A: &str = \"Ghostty\";\n").is_empty(), "and so may an inner one");
        assert_eq!(rust("#[r#cfgx(test)]\nconst A: &str = \"Ghostty\";\n"), [(2, "ghostty")], "the whole name must match");
    }

    #[test]
    fn a_test_constant_ends_at_its_semicolon() {
        let src = "#[cfg(test)]\nconst PROFILE: &str = if true { \"safe\" } else { \"Ghostty\" };\nconst AFTER: &str = \"Konsole\";\n";
        assert_eq!(rust(src), [(3, "konsole")]);
        let statics = "#[cfg(test)]\npub static S: T = T { a: { \"x\" }, b: \"Ghostty\" };\n#[cfg(test)]\nconst fn f() -> u8 { 0 }\nconst B: &str = \"Tilix\";\n";
        assert_eq!(rust(statics), [(5, "tilix")], "a `const fn` still ends at its block");
        let local = "fn f(c: bool) { #[cfg(test)] let x = if c { \"a\" } else { \"Ghostty\" }; let y = \"Konsole\"; }\n";
        assert_eq!(rust(local), [(1, "konsole")]);
        let closure = "fn f() { #[cfg(test)] let g = |a, b| if a { b } else { \"Ghostty\" }; let y = \"Konsole\"; }\n";
        assert_eq!(rust(closure), [(1, "konsole")], "a `,` in a test `let` does not end it");
        let block = "const V: [&str; 2] = [#[cfg(test)] const { \"fixture\" }, \"Ghostty\"];\n";
        assert_eq!(rust(block), [(1, "ghostty")], "an inline `const` block ends at its block");
        let commented = "const V: [&str; 2] = [#[cfg(test)] const /* a /* b */ */ // c\n { \"fixture\" }, \"Ghostty\"];\n";
        assert_eq!(rust(commented), [(2, "ghostty")], "and so does one with a comment before its block");
        assert_eq!(rust("fn f<#[cfg(test)] const N: usize, T>() -> &'static str { \"Ghostty\" }"), [(1, "ghostty")]);
        assert_eq!(rust("fn g<T, #[cfg(test)] const N: usize>() -> &'static str { \"Konsole\" }"), [(1, "konsole")]);
        let generic_default = "struct Foo<#[cfg(test)] const N: usize = { 1 }> {}\npub const LABEL: &str = \"Ghostty\";\n";
        assert_eq!(rust(generic_default), [(2, "ghostty")]);
        let comparison = "#[cfg(test)]\nconst A: bool = 1 >= 2 && 3 > 2;\nconst B: &str = \"Tilix\";\n";
        assert_eq!(rust(comparison), [(3, "tilix")]);
        let comparison_block = "#[cfg(test)]\nconst A: &str = if 2 > 1 { \"Ghostty\" } else { \"fixture\" };\nconst B: &str = \"Tilix\";\n";
        assert_eq!(rust(comparison_block), [(3, "tilix")]);
        let generic_comma = "struct S<#[cfg(test)] const N: usize = 0, const M: usize = { \"Ghostty\".len() }>;\n";
        assert_eq!(rust(generic_comma), [(1, "ghostty")]);
        let generic_close = "struct T<#[cfg(test)] const N: usize = 0> { a: u8 }\nconst C: &str = \"Konsole\";\n";
        assert_eq!(rust(generic_close), [(2, "konsole")]);
        let generic_block = "#[cfg(test)]\nstruct S<const N: usize = { 1 + 1 }> { #[doc = \"Ghostty\"] a: [u8; N] }\nconst B: &str = \"Tilix\";\n";
        assert_eq!(rust(generic_block), [(3, "tilix")], "a block in the item's generics does not end it");
        let parameter_block = "#[cfg(test)]\nfn g(a: [u8; { 2 }]) -> &'static str { \"Ghostty\" }\nconst B: &str = \"Tilix\";\n";
        assert_eq!(rust(parameter_block), [(3, "tilix")], "and neither does a block in a parameter type");
    }

    #[test]
    fn a_test_generic_parameter_ends_with_its_list() {
        for src in [
            "pub fn f<#[cfg(test)] T>() -> &'static str { \"Ghostty\" }\n",
            "pub fn f<A, #[cfg(test)] T>() -> &'static str { \"Ghostty\" }\n",
            "pub fn f<#[cfg(test)] 'a>() -> &'static str { \"Ghostty\" }\n",
            "pub fn f<'a, #[cfg(test)] 'b: 'a>() -> &'static str { \"Ghostty\" }\n",
            "pub fn f<A, #[cfg(test)] const N: usize>() -> &'static str { \"Ghostty\" }\n",
            "pub fn r#if<A, #[cfg(test)] r#fn>() -> &'static str { \"Ghostty\" }\n",
            "pub fn π<A, #[cfg(test)] π>() -> &'static str { \"Ghostty\" }\n",
            "mod m { pub fn f<A, #[cfg(test)] T: Into<Vec<u8>>>() -> &'static str { \"Ghostty\" } }\n",
            "mod m { pub fn f<#[cfg(test)] F: Fn(u8) -> Vec<u8>, B>() -> &'static str { \"Ghostty\" } }\n",
            "pub fn f<A, #[cfg(test)] F: for<'a> Fn(&'a u8) -> u8>() -> &'static str { \"Ghostty\" }\n",
            "struct S<A: Into<Vec<u8>>, #[cfg(test)] T = Vec<Vec<u8>>> { #[doc = \"Ghostty\"] a: A }\n",
            "enum E<#[cfg(test)] T> { #[doc = \"Ghostty\"] A }\n",
            "union U<#[cfg(test)] T> { #[doc = \"Ghostty\"] a: u8 }\n",
            "trait T<A, #[cfg(test)] B> { const N: &'static str = \"Ghostty\"; }\n",
            "type A<B, #[cfg(test)] T> = [u8; \"Ghostty\".len()];\n",
            "impl<A, #[cfg(test)] T> S<A> { const N: &'static str = \"Ghostty\"; }\n",
            "fn f(g: impl for<'a, #[cfg(test)] 'b> Fn(&'a u8)) -> &'static str { \"Ghostty\" }\n",
        ] {
            assert_eq!(rust(src), [(1, "ghostty")], "{src}");
        }
        let bound = "fn f<#[cfg(test)] T: A<{ \"Konsole\".len() }>, U>() -> &'static str { \"Ghostty\" }\n";
        assert_eq!(rust(bound), [(1, "ghostty")], "the parameter's own bound stays test code");
        let compared = "fn f(a: u8) -> S { S { b: g::<u8>(a), #[cfg(test)] c: a > 1 && \"Konsole\".is_empty(), d: \"Ghostty\" } }\n";
        assert_eq!(rust(compared), [(1, "ghostty")], "a `>` in a field after a closed list is a comparison");
    }

    #[test]
    fn a_test_closure_parameter_ends_with_its_list() {
        for src in [
            "fn f() -> &'static str { g(|#[cfg(test)] a| \"Ghostty\") }\n",
            "fn f() -> &'static str { g(|a, #[cfg(test)] b| \"Ghostty\") }\n",
            "fn f() -> &'static str { g(move |a: u8, #[cfg(test)] b: Vec<u8>| { \"Ghostty\" }) }\n",
            "fn f() { let g = |S { a, .. }, #[cfg(test)] b: Vec<u8>| \"Ghostty\"; }\n",
            "fn f(a: bool, b: bool) { let c = a || b; let g = |a, #[cfg(test)] b| \"Ghostty\"; }\n",
            "fn f() { let g = |#[cfg(test)] a||| \"Ghostty\"; }\n",
        ] {
            assert_eq!(rust(src), [(1, "ghostty")], "{src}");
        }
        let arm =
            "fn f(n: u8) -> bool { match n { | 0 | 1 | 2 => a || b, #[cfg(test)] 3 | 4 => \"Konsole\".is_empty(), _ => \"Ghostty\".is_empty() } }\n";
        assert_eq!(rust(arm), [(1, "ghostty")], "a `|` in a test arm's pattern does not end the arm");
        let after_let = "fn f(n: u8) -> bool { match n { 0 => if let | Some(_) = g() { true } else { false }, #[cfg(test)] 1 | 2 => \"Konsole\".is_empty(), _ => \"Ghostty\".is_empty() } }\n";
        assert_eq!(rust(after_let), [(1, "ghostty")], "a leading `|` in a `let` pattern before the arm opens no closure");
    }

    #[test]
    fn another_attribute_beside_a_test_attribute_keeps_the_context_of_the_item() {
        for src in [
            "fn f(n: u8) -> S { S { #[allow(unused)] #[cfg(test)] a: n < 3, b: \"Ghostty\" } }\n",
            "fn f(n: u8) -> S { S { b: 1, #[allow(unused)] #[expect(dead_code)] /* c */ #[cfg(test)] a: n < 3, c: \"Ghostty\" } }\n",
            "fn f(n: u8) -> S { S { #[allow(unused)] #[cfg(test)] #[expect(dead_code)] a: { n } < 3, b: \"Ghostty\" } }\n",
            "fn f() -> S { S { #[allow(unused)] #[cfg(test)] a: { true } && \"Konsole\".is_empty(), b: \"Ghostty\" } }\n",
            "fn f(n: u8) -> S { S { #[bound(where)] #[cfg(test)] a: n < 3, b: \"Ghostty\" } }\n",
            "fn f(n: u8) { #[kind(struct)] g((S { #[cfg(test)] a: n < 3, b: \"Ghostty\" })); }\n",
            "struct S<#[allow(unused)] #[cfg(test)] const N: usize = 0, const M: usize = { \"Ghostty\".len() }>;\n",
            "const V: [fn(u8, u8) -> &'static str; 1] = [#[cfg(test)] #[allow(unused)] |_, _| \"Konsole\", |_, _| \"Ghostty\"];\n",
        ] {
            assert_eq!(rust(src), [(1, "ghostty")], "{src}");
        }
        let declared = "struct S { #[allow(unused)] #[cfg(test)] a: HashMap<u8, [u8; \"Konsole\".len()]>, b: u8 }\nconst B: &str = \"Ghostty\";\n";
        assert_eq!(rust(declared), [(2, "ghostty")], "a declared field keeps its type");
    }

    #[test]
    fn a_test_attribute_on_a_field_variant_arm_or_element_ends_with_it() {
        for src in [
            "struct S { #[cfg(test)] a: u8 }\nconst X: &str = \"Ghostty\";\n",
            "struct S { #[cfg(test)] a: u8, b: u8 }\nfn f() -> &'static str { \"Ghostty\" }\n",
            "enum E { #[cfg(test)] A, B }\nfn f() -> &'static str { \"Ghostty\" }\n",
            "fn f(k: u8) -> &'static str { match k { #[cfg(test)] 1 => \"a\", _ => \"Ghostty\" } }\n",
            "const V: [&str; 2] = [#[cfg(test)] \"a\", \"Ghostty\"];\n",
            "fn f(#[cfg(test)] a: u8) -> &'static str { \"Ghostty\" }\n",
            "fn f() -> S { S { #[cfg(test)] a: 1, b: \"Ghostty\" } }\n",
        ] {
            assert_eq!(rust(src), [(src.lines().count(), "ghostty")], "{src}");
        }
        let guarded_arm = "fn f(k: u8) -> &'static str { match k { 0 => \"a\", #[cfg(test)] n if n > 0 => \"Ghostty\", _ => \"b\" } }\n\
                           const X: &str = \"Konsole\";\n";
        assert_eq!(rust(guarded_arm), [(2, "konsole")]);
        let shifted_discriminant = "enum E { #[cfg(test)] A = 1 << 1, #[doc = \"Ghostty\"] B = 3 }\n";
        assert_eq!(rust(shifted_discriminant), [(1, "ghostty")], "a shift in a test variant's discriminant opens no angle brackets");
        let compared_discriminant = "enum E { #[cfg(test)] A = (1 < 2) as isize + X < Y, #[doc = \"Ghostty\"] B = 3 }\n";
        assert_eq!(rust(compared_discriminant), [(1, "ghostty")], "and neither does a comparison");
        for src in [
            "enum E { #[cfg(test)] A = { 1 } + \"Konsole\".len() as isize, #[doc = \"Ghostty\"] B = 9 }\n",
            "enum E { #[cfg(test)] A = { 1 } + \"Konsole\".len() as isize }\nconst X: &str = \"Ghostty\";\n",
            "enum E { #[cfg(test)] A(u8) = { 1 } * { \"Konsole\".len() as isize }, #[doc = \"Ghostty\"] B = 9 }\n",
        ] {
            assert_eq!(rust(src), [(src.lines().count(), "ghostty")], "a test variant's discriminant goes on after a block in it: {src}");
        }
        let struct_variant = "enum E { #[cfg(test)] A { a: u8 }, #[doc = \"Ghostty\"] B }\n";
        assert_eq!(rust(struct_variant), [(1, "ghostty")], "a test struct variant still ends at its body");
        let compared_field = "fn f(n: u8) -> S { S { #[cfg(test)] a: n < 3, b: \"Ghostty\" } }\n";
        assert_eq!(rust(compared_field), [(1, "ghostty")], "a `<` in a test field's initializer is a comparison");
        let block_field = "fn f() -> S { S { #[cfg(test)] a: { true } && \"Konsole\".is_empty(), b: \"Ghostty\" } }\n";
        assert_eq!(rust(block_field), [(1, "ghostty")], "a test field's initializer goes on after a block in it");
        for src in [
            "fn f() -> S { S { #[cfg(test)] π: { true } && \"Konsole\".is_empty(), b: \"Ghostty\" } }\n",
            "fn f() -> S { S { #[cfg(test)] r#π: { true } && \"Konsole\".is_empty(), b: \"Ghostty\" } }\n",
            "fn f() -> S { S { #[cfg(test)] aπb: { true } && \"Konsole\".is_empty(), b: \"Ghostty\" } }\n",
            "fn f() -> S { S { #[cfg(test)] πa: { true } && \"Konsole\".is_empty(), b: \"Ghostty\" } }\n",
        ] {
            assert_eq!(rust(src), [(1, "ghostty")], "a field name that is not ASCII starts the initializer: {src}");
        }
        let tuple_field = "fn f() -> S { S { #[cfg(test)] 1: { true } && \"Konsole\".is_empty(), 0: \"Ghostty\" } }\n";
        assert_eq!(rust(tuple_field), [(1, "ghostty")], "a tuple index as a field name starts the initializer");
        let unicode_declared = "struct S { #[cfg(test)] π: HashMap<u8, [u8; \"Konsole\".len()]>, b: u8 }\nconst B: &str = \"Ghostty\";\n";
        assert_eq!(rust(unicode_declared), [(2, "ghostty")], "a declared field with such a name keeps its type");
        let last_block_field = "fn f() -> S { S { b: 1, #[cfg(test)] a: { 1 } + \"Konsole\".len() } }\nconst B: &str = \"Ghostty\";\n";
        assert_eq!(rust(last_block_field), [(2, "ghostty")], "and ends at the brace that closes the struct expression");
        let comma_block_field = "fn f() -> S { S { #[cfg(test)] a: if c { g(1, \"Konsole\") } else { 2 }, b: \"Ghostty\" } }\n";
        assert_eq!(rust(comma_block_field), [(1, "ghostty")], "a `,` inside a block of the initializer does not end the field");
        let generic_initializer = "fn f() -> S { S { #[cfg(test)] a: g::<u8, u8>(\"Konsole\"), b: \"Ghostty\" } }\n";
        assert_eq!(rust(generic_initializer), [(1, "ghostty")], "a `::<` in a test field's initializer opens generic arguments");
        let declared_field = "struct S { #[cfg(test)] a: HashMap<u8, [u8; \"Konsole\".len()]>, b: u8 }\nconst B: &str = \"Ghostty\";\n";
        assert_eq!(rust(declared_field), [(2, "ghostty")], "a `<` in a test field's type opens generic arguments");
        let variant_field = "enum E { V { #[cfg(test)] a: HashMap<u8, [u8; \"Konsole\".len()]>, b: u8 } }\nconst B: &str = \"Ghostty\";\n";
        assert_eq!(rust(variant_field), [(2, "ghostty")], "and so does one in a test field of a variant");
        let alias = "#[cfg(test)]\ntype A = HashMap<u8, [u8; \"Konsole\".len()]>;\nconst B: &str = \"Ghostty\";\n";
        assert_eq!(rust(alias), [(3, "ghostty")], "a `<` in a test type alias opens generic arguments");
        let bound = "#[cfg(test)]\nfn f() -> impl Iterator<Item = u8> + Into<HashMap<u8, u8>> { \"Konsole\" }\nconst B: &str = \"Ghostty\";\n";
        assert_eq!(rust(bound), [(3, "ghostty")], "and so does one after an associated type binding");
        let guard_comparison = "fn f(n: i8) -> &'static str { match n { #[cfg(test)] n if n < 0 => \"Konsole\", _ => \"Ghostty\" } }\n";
        assert_eq!(rust(guard_comparison), [(1, "ghostty")], "a `<` in a guard is a comparison");
        let block_guard = "fn f(n: u8) -> &'static str { match n { #[cfg(test)] n if { n == 0 } => \"Ghostty\", _ => \"Tilix\" } }\n";
        assert_eq!(rust(block_guard), [(1, "tilix")], "a block in a guard does not end the arm");
        let blocks_guard =
            "fn f(n: u8) -> &'static str { match n { #[cfg(test)] n if { n > 0 } && matches! { n, 1 } => \"Ghostty\", _ => \"Tilix\" } }\n";
        assert_eq!(rust(blocks_guard), [(1, "tilix")], "and neither do several");
        let raw_guard =
            "fn f(x: u8) -> &'static str { match x { #[cfg(test)] x if { x == 0 } && r#\"ok, #\"#.is_empty() => \"Ghostty\", _ => \"Tilix\" } }\n";
        assert_eq!(rust(raw_guard), [(1, "tilix")], "a raw string after a block in a guard does not end the arm");
        let raw_name_guard =
            "fn f(r#type: u8) -> &'static str { match r#type { #[cfg(test)] x if { x == 0 } && r#type == 1 => \"Ghostty\", _ => \"Tilix\" } }\n";
        assert_eq!(rust(raw_name_guard), [(1, "tilix")], "and neither does a raw identifier");
        let unicode_raw_guard = "fn f(s: S, π: u8) -> &'static str { match s { #[cfg(test)] S { .. } if r#π > 0 => \"Ghostty\", _ => \"Tilix\" } }\n";
        assert_eq!(rust(unicode_raw_guard), [(1, "tilix")], "nor a raw identifier that is not ASCII");
        for src in [
            "fn f(s: S) -> &'static str { match s { #[cfg(test)] S { .. } if pred::<u8, u16>() => \"Ghostty\", _ => \"Tilix\" } }\n",
            "fn f(s: S) -> &'static str { match s { #[cfg(test)] S { .. } if pred:: <Vec<u8>, fn() -> u8>() => \"Ghostty\", _ => \"Tilix\" } }\n",
            "fn f(s: S, a: u8) -> &'static str { match s { #[cfg(test)] S { .. } if a < 3 && a > 1 => \"Ghostty\", _ => \"Tilix\" } }\n",
            "fn f(s: S) -> &'static str { match s { #[cfg(test)] S { .. } if pred::<{ 1 << 2 }>() => \"Ghostty\", _ => \"Tilix\" } }\n",
        ] {
            assert_eq!(rust(src), [(1, "tilix")], "a `,` in a guard's generic arguments does not end the arm: {src}");
        }
        let comparison_comma = "fn f(s: S, a: u8) -> bool { match s { #[cfg(test)] S { .. } => a < 3, _ => \"Ghostty\".is_empty() } }\n";
        assert_eq!(rust(comparison_comma), [(1, "ghostty")], "a `<` that is a comparison opens no generic arguments");
        for src in [
            "fn f(n: u8) -> bool { match n { #[cfg(test)] 0 => { true } _ if \"Ghostty\".is_empty() && <S as T<u8>>::OK => true, _ => false } }\n",
            "fn f(n: u8) -> bool { match n { #[cfg(test)] 0 => { true } _ if \"Ghostty\".is_empty() && <S as T<u8, u16>>::OK => true, _ => false } }\n",
        ] {
            assert_eq!(rust(src), [(1, "ghostty")], "a `,` in a qualified path does not hide the next arm's guard: {src}");
        }
        let block_body = "fn f(n: u8) -> &'static str { match n { #[cfg(test)] n if { n == 0 } => { \"Ghostty\" } _ => \"Tilix\" } }\n";
        assert_eq!(rust(block_body), [(1, "tilix")], "an arm whose body is a block ends with that block");
        let if_body = "fn f(k: bool) -> &'static str { match k { #[cfg(test)] true => if k { \"a\" } else { \"Ghostty\" } _ => \"Tilix\" } }\n";
        assert_eq!(rust(if_body), [(1, "tilix")], "and so does one whose body is an `if` without a `,` after it");
        let statement = "fn f(n: u8) -> u8 { #[cfg(test)] { let _ = \"Ghostty\"; } match n { _ => { let _ = \"Tilix\"; 0 } } }\n";
        assert_eq!(rust(statement), [(1, "tilix")], "a `=>` inside a later block does not extend a test block");
        let arm_comparison = "fn f(n: i8) -> bool { match n { #[cfg(test)] 0 => n < 1, _ => \"Ghostty\".is_empty() } }\n";
        assert_eq!(rust(arm_comparison), [(1, "ghostty")], "and so is a `<` in the arm's expression");
        let cast_arm = "fn f(p: *const ()) -> bool { match p { #[cfg(test)] _ => p as *const Pair<u8, u16> == other(\"Konsole\"), _ => \"Ghostty\".is_empty() } }\n";
        assert_eq!(rust(cast_arm), [(1, "ghostty")], "a cast type can have comma-separated generic arguments");
        let cast_loop = "fn f(x: u16, y: u8) { #[cfg(test)] while x as u8 * y < 3 { break; } let _ = \"Ghostty\"; }\n";
        assert_eq!(rust(cast_loop), [(1, "ghostty")], "a `<` after multiplication following a cast is a comparison");
        let numeric_arm = "fn f(n: i8) { match n { 0 => \"\", #[cfg(test)] 1 => 3 > n && n < 3 && \"Ghostty\".is_empty(), _ => \"Tilix\" } }\n";
        assert_eq!(rust(numeric_arm), [(1, "tilix")], "a `>` in an arm after a numeric pattern does not end the arm");
        let turbofish = "fn f(n: u8) -> &'static str { match n { #[cfg(test)] n if g::<u8, u8>(n) => \"Konsole\", _ => \"Ghostty\" } }\n";
        assert_eq!(rust(turbofish), [(1, "ghostty")], "a `::<` in a guard opens generic arguments");
        let nested = "fn f(n: u8) -> &'static str { match n { #[cfg(test)] 0 => g::<Vec<u8>, u8>(\"Konsole\"), _ => \"Ghostty\" } }\n";
        assert_eq!(rust(nested), [(1, "ghostty")], "and a `<` inside them opens nested ones");
        let literal_guard = "fn f(n: u8) -> &'static str { match n { 0 => \"a\", #[cfg(test)] 1 if n > 0 => \"Konsole\", _ => \"Ghostty\" } }\n";
        assert_eq!(rust(literal_guard), [(1, "ghostty")], "a guard after a literal pattern is not a generic parameter");
        let raw_if = "#[cfg(test)]\nfn r#if<T, U>() -> &'static str { \"Konsole\" }\nconst A: &str = \"Ghostty\";\n";
        assert_eq!(rust(raw_if), [(3, "ghostty")], "a raw identifier `r#if` does not start a guard");
        let raw_where = "fn f() -> S { S { #[cfg(test)] r#where: 1, b: \"Ghostty\" } }\n";
        assert_eq!(rust(raw_where), [(1, "ghostty")], "and `r#where` does not start a `where` clause");
        let spaced = "fn f(n: u8) -> &'static str { match n { #[cfg(test)] 0 => g:: <u8, u8>(\"Konsole\"), _ => \"Ghostty\" } }\n";
        assert_eq!(rust(spaced), [(1, "ghostty")], "a `::` and white space before `<` open generic arguments");
        let qualified = "fn f(n: u8) -> &'static str { match n { #[cfg(test)] 0 => <S as T<u8, u8>>::g(\"Konsole\"), _ => \"Ghostty\" } }\n";
        assert_eq!(rust(qualified), [(1, "ghostty")], "so does a `<` that starts a qualified path");
        let qualified_guard =
            "fn f(n: u8) -> &'static str { match n { #[cfg(test)] n if <S as T<u8, u8>>::f(\"Ghostty\") => \"\", _ => \"Tilix\" } }\n";
        assert_eq!(rust(qualified_guard), [(1, "tilix")], "a qualified path can start a guard");
        let nested_qualified = "fn f(n: u8) -> &str { match n { #[cfg(test)] 0 => <<S as T>::A as U<u8, u8>>::f(\"Konsole\"), _ => \"Ghostty\" } }";
        assert_eq!(rust(nested_qualified), [(1, "ghostty")], "a nested qualified path can start with two adjacent angle brackets");
        let ranked_field = "struct S(#[cfg(test)] for<'a, 'b> fn(&'a str, &'b str) -> [u8; \"Ghostty\".len()], [u8; \"Tilix\".len()]);\n";
        assert_eq!(rust(ranked_field), [(1, "tilix")], "a lifetime binder can start a tuple field type");
        let unicode_if = "#[cfg(test)]\nfn πif<T, U>() -> &'static str { \"Konsole\" }\nconst A: &str = \"Ghostty\";\n";
        assert_eq!(rust(unicode_if), [(3, "ghostty")], "an `if` at the end of a longer name is not the keyword");
        let unicode_if_prefix = "#[cfg(test)]\nfn ifπ<T, U>() -> &'static str { \"Konsole\" }\nconst A: &str = \"Ghostty\";\n";
        assert_eq!(rust(unicode_if_prefix), [(3, "ghostty")], "an `if` at the start of a longer name is not the keyword");
        let loop_statement = "fn f(n: u8) { #[cfg(test)] while n < 3 { let _ = \"Konsole\"; } let _ = \"Ghostty\"; }\n";
        assert_eq!(rust(loop_statement), [(1, "ghostty")], "a `<` in a test loop's condition is a comparison");
        let float_condition = "fn f(n: f64) { #[cfg(test)] while n + 1. < 2. { break; } let _ = \"Ghostty\"; }\n";
        assert_eq!(rust(float_condition), [(1, "ghostty")], "a float with a trailing dot ends an operand");
        let try_condition = "fn f() { #[cfg(test)] while next()? < 3 { let _ = \"Konsole\"; } let _ = \"Ghostty\"; }\n";
        assert_eq!(rust(try_condition), [(1, "ghostty")], "a `<` after a postfix `?` is a comparison");
        let labeled_loop = "fn f(n: u8) { #[cfg(test)] 'outer: while n < 3 { let _ = \"Konsole\"; break 'outer; } let _ = \"Ghostty\"; }\n";
        assert_eq!(rust(labeled_loop), [(1, "ghostty")], "a label before a test loop leaves its condition an expression");
        let commented_comparison =
            "fn f(r#if: u8) { #[cfg(test)] while r#if /* limit /* nested */ */ // upper bound?\n < 3 { break; } let _ = \"Ghostty\"; }\n";
        assert_eq!(rust(commented_comparison), [(2, "ghostty")], "comments after a raw identifier do not change the comparison");
        let shift_condition = "fn f(n: u8) { #[cfg(test)] while n << 1 != 0 { break; } let _ = \"Ghostty\"; }\n";
        assert_eq!(rust(shift_condition), [(1, "ghostty")], "a left shift in a test loop's condition opens no angle brackets");
        let shift_assignment = "fn f(mut n: u8) { match n { #[cfg(test)] 0 => n <<= 1, _ => drop(\"Ghostty\") } }\n";
        assert_eq!(rust(shift_assignment), [(1, "ghostty")], "a shift assignment in an arm leaves the next arm visible");
        let unicode_operand = "fn f(π: u8) { #[cfg(test)] while π < 3 { break; } let _ = \"Ghostty\"; }\n";
        assert_eq!(rust(unicode_operand), [(1, "ghostty")], "a `<` after a non-ASCII name is a comparison");
        let commented_parameter = "struct S</* c */ #[cfg(test)] const N: usize = 1> { a: u8 }\nconst C: &str = \"Ghostty\";\n";
        assert_eq!(rust(commented_parameter), [(2, "ghostty")], "a comment before a test generic parameter does not hide it");
        let generic = "#[cfg(test)]\nfn f<A, B>() -> Vec<(A, B)> { \"Ghostty\".into() }\n#[cfg(test)]\nstruct M { m: HashMap<u8, u8> }\n";
        assert!(rust(generic).is_empty(), "a `,` between `<` and `>` does not end the item");
        let bounds = "#[cfg(test)]\nfn h<T, U>() where T: Clone, U: Copy, { let _ = \"Ghostty\"; }\nconst A: &str = \"Konsole\";\n";
        assert_eq!(rust(bounds), [(3, "konsole")], "a `,` in a `where` clause does not end the item");
    }

    #[test]
    fn a_marker_comment_lets_its_line_name_an_app() {
        let src = "const A: &str = \"iTerm2 settings\"; // brand-ok: the settings domain\n\
                   const B: &str = \"brand-ok iTerm2\";\n\
                   // brand-ok\n\
                   const C: &str = \"iTerm2\";\n\
                   const D: &str = \"Ghostty /* brand-ok */\";\n\
                   const E: &str = \"Ghostty\"; /* brand-ok */\n\
                   const F: &str = \"first line\n\
                   then WezTerm\"; // brand-ok\n\
                   const G: [&str; 2] = [\"iTerm2\", \"Ghostty\"]; // brand-ok\n\
                   /// Docs: iTerm2 brand-ok\n";
        assert_eq!(rust(src), [(2, "iterm2"), (4, "iterm2"), (5, "ghostty"), (7, "wezterm"), (9, "iterm2"), (9, "ghostty"), (10, "iterm2")]);
        let doc_beside = "/** Settings domain. */ const DOMAIN: &str = \"Ghostty\"; // brand-ok\n\
                          /** Tilix */ const X: &str = \"a\"; // brand-ok\n";
        assert_eq!(rust(doc_beside), [(2, "tilix")], "a doc comment does not count as a string literal, and the marker does not cover it");
        for shared in [
            "const A: (&str, u8) = (\"Ghostty\", 1); // brand-ok\n",
            "const A: (&str, f64) = (\"Ghostty\", 1.5e-3); // brand-ok\n",
            "const A: (&str, char) = (\"Ghostty\", 'x'); // brand-ok\n",
            "const A: (&str, u8) = (\"Ghostty\", b'x'); // brand-ok\n",
            "const A: (&str, bool) = (\"Ghostty\", true); // brand-ok\n",
            "const A: &str = \"Ghostty\"; #[cfg(test)] const N: u8 = 0; // brand-ok\n",
            "const A: (&str, u8) = (\"Ghostty\", \u{200E}1); // brand-ok\n",
            "const A: (&str, u8) = (\"Ghostty\",\u{85}1); // brand-ok\n",
            "const A: (&str, bool) = (\"Ghostty\", \u{200F}true); // brand-ok\n",
            "const A: (bool, &str) = (true\u{2029}, \"Ghostty\"); // brand-ok\n",
        ] {
            assert_eq!(rust(shared), [(1, "ghostty")], "any other literal on the line voids the marker: {shared}");
        }
        let names = "const A2: &'static str = \"Ghostty\"; // brand-ok\nstatic S_1: &str = r#\"Tilix\"#; // brand-ok\n";
        assert!(rust(names).is_empty(), "a name with digits and a lifetime are not literals");
    }

    fn lines(kind: Kind, text: &str) -> Vec<(usize, &'static str)> {
        scan("f", kind, text).into_iter().map(|h| (h.line, h.name)).collect()
    }

    #[test]
    fn reads_manifest_fields_markdown_and_other_text() {
        let manifest = "[package]\nname = \"tabby-x\"\ndescription = \"Like Tabby\"\nkeywords = [\n    \"zellij\",\n]\n[lib]\ndescription.workspace = true\n\n[dependencies]\nalacritty = \"1\"\n";
        assert_eq!(lines(Kind::Manifest, manifest), [(3, "tabby"), (5, "zellij")]);
        assert!(lines(Kind::Manifest, "\"description\" = \"GhosttyA\"\n").is_empty());
        assert!(lines(Kind::Manifest, "\"description\" = \"Ghostty\\u0041\"\n").is_empty());
        assert_eq!(lines(Kind::Manifest, "description = \"Ghostty\"\n"), [(1, "ghostty")]);
        let escaped = scan("f", Kind::Manifest, "name = \"plain\"\ndescription = \"Gh\\u006Fstty\"\n");
        assert_eq!((escaped[0].line, escaped[0].name, escaped[0].context.as_str()), (2, "ghostty", "Ghostty"));
        let commented = "keywords = [\n    \"terminal\", # Contrast with Ghostty\n    \"zellij\",\n]\n";
        assert_eq!(lines(Kind::Manifest, commented), [(3, "zellij")]);
        assert_eq!(lines(Kind::Manifest, "description = \"\"\"\nWorks like Ghostty\n\"\"\"\nname = \"ghostty\"\n"), [(2, "ghostty")]);
        assert_eq!(lines(Kind::Manifest, "description = \"brand-ok Ghostty\" # brand-ok\n"), [(1, "ghostty")], "a manifest takes no marker");
        let quoted = "\"description\" = \"Like Ghostty\"\n'keywords' = [\"tilix\"]\n[workspace]\npackage.\"description\" = \"Konsole\"\n";
        assert_eq!(lines(Kind::Manifest, quoted), [(1, "ghostty"), (2, "tilix"), (4, "konsole")], "a quoted or dotted key is the same key");
        let example = "[package.metadata]\nexample = \"\"\"\n\"description\" = \"Ghostty\"\n\"\"\"\n";
        assert!(lines(Kind::Manifest, example).is_empty(), "a key inside another value is text");
        let tables =
            "[[package.metadata.keywords]]\nx = \"plain\"\n[package.metadata.other]\nx = \"Ghostty\"\n[[package.metadata.keywords]]\nx = \"plain\"\n";
        assert!(lines(Kind::Manifest, tables).is_empty());
        assert!(lines(Kind::Manifest, "dep = { description = \"plain\", note = \"Ghostty\" }\n").is_empty());
        assert_eq!(lines(Kind::Manifest, "[package.metadata]\ndep = { description = \"Ghostty\" }\n"), [(2, "ghostty")]);
        let entries = "[package.metadata]\nentries = [\n    { description = \"Ghostty\" },\n    [{ keywords = [\"tilix\"] }],\n]\n";
        assert_eq!(lines(Kind::Manifest, entries), [(3, "ghostty"), (4, "tilix")]);
        assert_eq!(lines(Kind::Manifest, "[package]\ndescription = \"\"\"\nWindows\nTerminal\n\"\"\"\n"), [(3, "windows terminal")]);
        assert!(lines(Kind::Manifest, "description = \"\"\"\nWorks on Windows\n\nTerminal profiles\n\"\"\"\n").is_empty());
        assert_eq!(lines(Kind::Manifest, "description = \"Ghostty\"\n[\n"), [(1, "ghostty")], "a manifest that does not parse is read whole");
        assert_eq!(lines(Kind::Markdown, "# Title\n\nWorks like Ghostty <!-- brand-ok -->\n"), [(3, "ghostty")]);
        assert_eq!(
            lines(Kind::Markdown, "Settings from Windows\nTerminal or GNOME Terminal\n\nWindows\n"),
            [(1, "windows terminal"), (2, "gnome terminal")]
        );
        assert!(lines(Kind::Markdown, "## Windows\n\nTerminal profiles\n").is_empty(), "an empty line between the words ends the run");
        assert_eq!(lines(Kind::Text, "Keywords=terminal;wezterm;\nMimeType=x-wezterm; # brand-ok\n"), [(1, "wezterm")]);
    }

    #[test]
    fn test_code_and_the_lockfile_are_not_read() {
        for (path, kind) in [
            ("crates/x/src/lib.rs", Some(Kind::Rust)),
            ("crates/x/src/contests.rs", Some(Kind::Rust)),
            ("crates/x/src/tests.rs", None),
            ("crates/x/src/parse_tests.rs", None),
            ("crates/x/src/tests_vt.rs", None),
            ("crates/x/tests/it/main.rs", None),
            ("crates/x/tests/fixtures/profile.json", None),
            ("crates/x/benches/parse.rs", None),
            ("Cargo.lock", None),
            ("Cargo.toml", Some(Kind::Manifest)),
            ("crates/x/Cargo.toml", Some(Kind::Manifest)),
            ("README.md", Some(Kind::Markdown)),
            ("docs/Guide.MD", Some(Kind::Markdown)),
            ("assets/app-icon/shellcraft.svg", Some(Kind::Text)),
            ("LICENSE-MIT", Some(Kind::Text)),
        ] {
            assert_eq!(kind_of(path), kind, "{path}");
        }
    }
}
