//! `cargo xtask unsafe`: the rules of AGENTS.md › `unsafe` for where `unsafe` code may live.
//!
//! - The root `Cargo.toml` sets `unsafe_code = "forbid"` in `[workspace.lints.rust]`.
//! - Each row of the allowlist in AGENTS.md › `unsafe` names a module of a `shellcraft` crate's
//!   library as `<crate>::<module path>`. The module is a file module, declared
//!   `#[allow(unsafe_code)] mod <name>;` in its parent module's file, and the declaration has no
//!   visibility. Each module on its path is declared `mod <name>;` at the top level of its own
//!   parent module's file, from the library root down.
//! - A member that holds a listed module sets its own lints: [`EXCEPTION_LINTS`], and every other
//!   workspace lint at the workspace's level. Every other member uses the workspace lints.
//! - No Rust file that Git tracks or would add uses `unsafe` code outside a listed module: the
//!   `unsafe` keyword, `global_asm`, or one of [`UNSAFE_ATTRIBUTES`]. Doc comment lines are read
//!   as Rust code outside inline code spans. A line is reported for `unsafe` followed by `{`,
//!   `fn`, `impl`, `trait`, `extern`, `static`, `mod` or `auto`, or for `#[unsafe(`, `global_asm`,
//!   `naked_asm` or one of [`UNSAFE_ATTRIBUTES`], because rustdoc compiles doc tests without the
//!   crate's lints. No file relaxes one of [`GUARD_LINTS`], except the
//!   `#[allow(unsafe_code)]` on a listed module's declaration.
//! - Inside a listed module, no item, field or method is declared plain `pub` and no macro is
//!   defined with `macro_rules!`. Items use `pub(crate)` or narrower visibility, so rustc rejects
//!   public re-exports of them. In a crate that holds one, no file outside the module writes a raw
//!   pointer type, `&raw const`, `&raw mut`, `addr_of` or `addr_of_mut`, or calls `include!`, and
//!   no file has a `path` attribute.
//! - No `rustflags` or `rustdocflags` value in a Cargo configuration file that Git tracks or would
//!   add holds one of [`LOWERING_FLAGS`].
//!
//! Files are read as Rust tokens: comments and string and character literals are skipped, and code
//! behind `cfg` is read like any other code.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Read;
use std::path::{Component, Path};

use craft_xtask::runner::StepLog;
use toml_edit::{Document, Item};

use crate::{layers, workspace};

/// The heading of the section of AGENTS.md that holds the allowlist.
const SECTION_HEADING: &str = "### `unsafe`";

/// The header row of the allowlist in AGENTS.md › `unsafe`.
const TABLE_HEADER: &str = "| Module | Why |";

/// The lint levels that relax a lint.
const RELAXING: &[&str] = &["allow", "warn", "expect"];

/// The attributes besides `unsafe` that the `unsafe_code` lint covers.
const UNSAFE_ATTRIBUTES: &[&str] = &["no_mangle", "export_name", "link_section"];

/// The lints that no file relaxes, and the lint groups that hold them, as `[<tool>::]<name>`.
/// `unsafe_code` may be relaxed only on a listed module's declaration.
const GUARD_LINTS: &[&str] =
    &["unsafe_code", "unsafe_op_in_unsafe_fn", "rust_2024_compatibility", "clippy::undocumented_unsafe_blocks", "clippy::restriction"];

/// The lints that a crate holding a listed module sets: the tool, the lint and the levels it may
/// have. The crate's other lints copy the workspace's.
const EXCEPTION_LINTS: &[(&str, &str, &[&str])] = &[
    ("rust", "unsafe_code", &["deny"]),
    ("rust", "unsafe_op_in_unsafe_fn", &["deny", "forbid"]),
    ("clippy", "undocumented_unsafe_blocks", &["deny", "forbid"]),
];

/// The largest Rust file the check reads, in bytes.
const MAX_SOURCE_BYTES: usize = 8 << 20;

/// The most block comment depths or distinct raw string hash counts tried per doc line.
const MAX_DOC_STATES: usize = 8;

/// The most following doc lines searched for a token after `unsafe`.
const MAX_FOLLOWER_LINES: usize = 64;

/// The most bytes of joined doc text searched for a token after `unsafe`.
const MAX_FOLLOWER_BYTES: usize = 64 * 1024;

/// The `kind` values of a library target in `cargo metadata` output.
const LIB_KINDS: &[&str] = &["lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"];

/// A row of the allowlist: the crate, and the path of the module in the crate's library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub krate: String,
    pub path: Vec<String>,
}

impl Listed {
    /// The module's own name, the last part of its path.
    fn name(&self) -> &str {
        self.path.last().map_or("", String::as_str)
    }
}

impl fmt::Display for Listed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}::{}", self.krate, self.path.join("::"))
    }
}

/// The level and text of an ATX heading on a trimmed Markdown line.
fn atx_heading(line: &str) -> Option<(usize, &str)> {
    let rest = line.trim_start_matches('#');
    let level = line.len() - rest.len();
    if !(1..=6).contains(&level) || !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let text = rest.trim();
    let before_closing = text.trim_end_matches('#');
    let text = if before_closing.is_empty() || before_closing.ends_with([' ', '\t']) { before_closing.trim_end() } else { text };
    Some((level, text))
}

/// The allowlist in AGENTS.md › `unsafe`: each row's crate and module, from the first table with
/// [`TABLE_HEADER`] in the section headed [`SECTION_HEADING`], outside fenced code blocks. The table
/// may be empty.
pub fn parse_table(agents: &str) -> Result<Vec<Listed>, String> {
    // The open fence's character and length. A fence closes on a line of only the same character,
    // at least as many times.
    let mut fence: Option<(char, usize)> = None;
    let mut all = agents.lines().map(str::trim).map(move |l| {
        let run = |c: char| l.chars().take_while(|&x| x == c).count();
        match fence {
            Some((c, len)) => {
                if run(c) >= len && l.chars().all(|x| x == c) {
                    fence = None;
                }
                ""
            }
            None => {
                fence = ['`', '~'].into_iter().map(|c| (c, run(c))).find(|&(c, n)| n >= 3 && (c == '~' || !l[n..].contains('`')));
                if fence.is_some() { "" } else { l }
            }
        }
    });
    if !all.any(|l| atx_heading(l) == Some((3, "`unsafe`"))) {
        return Err(format!("AGENTS.md has no section headed `` {SECTION_HEADING} ``"));
    }
    let mut lines = all.take_while(|l| !matches!(atx_heading(l), Some((1..=3, _))));
    if !lines.any(|l| l == TABLE_HEADER) {
        return Err(format!("AGENTS.md has no `unsafe` table with the header `{TABLE_HEADER}`"));
    }
    match lines.next() {
        Some(l) if l.contains('-') && l.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ')) => {}
        _ => return Err("AGENTS.md: the `unsafe` table has no separator row after its header".into()),
    }
    let mut out: Vec<Listed> = Vec::new();
    for line in lines.take_while(|l| l.starts_with('|')) {
        let inner = line
            .strip_prefix('|')
            .and_then(|l| l.strip_suffix('|'))
            .ok_or_else(|| format!("AGENTS.md `unsafe` table: `{line}` does not end with `|`"))?;
        let cells: Vec<&str> = inner.split('|').map(str::trim).collect();
        let [module, why] = cells.as_slice() else {
            return Err(format!("AGENTS.md `unsafe` table: `{line}` does not have two cells"));
        };
        let module = module
            .strip_prefix('`')
            .and_then(|m| m.strip_suffix('`'))
            .filter(|m| !m.is_empty() && !m.contains('`'))
            .ok_or_else(|| format!("AGENTS.md `unsafe` table: `{module}` is not a module in backticks"))?;
        let listed = parse_module(module).ok_or_else(|| format!("AGENTS.md `unsafe` table: `{module}` is not `<crate>::<module path>`"))?;
        if why.is_empty() {
            return Err(format!("AGENTS.md `unsafe` table: `{module}` has no reason"));
        }
        if out.contains(&listed) {
            return Err(format!("AGENTS.md `unsafe` table: `{module}` has more than one row"));
        }
        out.push(listed);
    }
    Ok(out)
}

/// `<crate>::<module>[::<module>...]` as a [`Listed`], or `None` when `text` is not one.
fn parse_module(text: &str) -> Option<Listed> {
    let mut parts = text.split("::");
    let krate = parts.next().filter(|k| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))?;
    let path: Vec<String> = parts.map(|p| is_identifier(p).then(|| p.to_owned())).collect::<Option<_>>()?;
    if path.is_empty() {
        return None;
    }
    Some(Listed { krate: krate.to_owned(), path })
}

/// Whether `text` is an ASCII Rust identifier other than `_`.
fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    text != "_" && chars.next().is_some_and(|c| c == '_' || c.is_ascii_alphabetic()) && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// A workspace member as the check reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    /// The text of its `Cargo.toml`.
    pub manifest: String,
    pub manifest_path: String,
    /// The folder of its manifest relative to the workspace root, with `/` between components
    /// (empty for the root itself), or `None` when it is outside the root.
    pub dir: Option<String>,
    /// The root file of its library target, relative to the workspace root.
    pub lib: Option<String>,
    /// The root files of all its targets, relative to the workspace root, or as Cargo gives them
    /// when they are outside it.
    pub roots: Vec<String>,
}

/// `path` relative to `root`, with `/` between components, or `None` when it is not inside `root`.
fn relative(path: &Path, root: &Path) -> Option<String> {
    let rest = path.strip_prefix(root).ok()?;
    rest.components()
        .map(|c| if let Component::Normal(part) = c { part.to_str() } else { None })
        .collect::<Option<Vec<_>>>()
        .map(|parts| parts.join("/"))
}

/// The workspace members in `cargo metadata --no-deps` output, without the text of their manifests.
fn members(metadata: &[u8]) -> Result<Vec<Member>, String> {
    let value: serde_json::Value = serde_json::from_slice(metadata).map_err(|e| format!("cargo metadata: {e}"))?;
    let text = |v: &serde_json::Value, key: &str| v.get(key).and_then(serde_json::Value::as_str).map(str::to_owned);
    let root = text(&value, "workspace_root").ok_or("cargo metadata: no `workspace_root`")?;
    let root = Path::new(&root);
    let packages = value.get("packages").and_then(serde_json::Value::as_array).ok_or("cargo metadata: no `packages` list")?;
    packages
        .iter()
        .map(|p| {
            let name = text(p, "name").ok_or("cargo metadata: a package has no name")?;
            let manifest_path = text(p, "manifest_path").ok_or_else(|| format!("cargo metadata: `{name}` has no manifest path"))?;
            let dir = Path::new(&manifest_path).parent().and_then(|d| relative(d, root));
            let mut lib = None;
            let mut roots = Vec::new();
            for t in p.get("targets").and_then(serde_json::Value::as_array).into_iter().flatten() {
                let src = text(t, "src_path").ok_or_else(|| format!("cargo metadata: a target of `{name}` has no source path"))?;
                let src = relative(Path::new(&src), root).unwrap_or(src);
                let mut kinds = t.get("kind").and_then(serde_json::Value::as_array).into_iter().flatten().filter_map(serde_json::Value::as_str);
                if kinds.any(|k| LIB_KINDS.contains(&k)) {
                    lib = Some(src.clone());
                }
                roots.push(src);
            }
            Ok(Member { name, manifest: String::new(), manifest_path, dir, lib, roots })
        })
        .collect()
}

/// A Rust file the check reads: its path relative to the workspace root, with `/` between
/// components, and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub path: String,
    pub text: String,
}

/// What a [`Token`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// An identifier or a keyword.
    Word,
    /// A raw identifier (`r#name`), which is never a keyword. Its text leaves out the `r#`.
    RawWord,
    /// One ASCII punctuation character.
    Punct,
    /// A literal, a lifetime or a label.
    Other,
}

/// A token of Rust source: what it is, its text, and the line it starts on, from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Token<'s> {
    kind: Kind,
    text: &'s str,
    line: usize,
}

impl Token<'_> {
    fn is_punct(&self, c: &str) -> bool {
        self.kind == Kind::Punct && self.text == c
    }

    fn is_word(&self, word: &str) -> bool {
        self.kind == Kind::Word && self.text == word
    }

    /// An identifier, raw or not.
    fn is_name(&self) -> bool {
        matches!(self.kind, Kind::Word | Kind::RawWord)
    }
}

/// Whether `c` starts an identifier: `_` or an `XID_Start` character, as in Rust.
fn starts_word(c: char) -> bool {
    c == '_' || unicode_ident::is_xid_start(c)
}

/// Whether `c` continues an identifier: an `XID_Continue` character, as in Rust.
fn continues_word(c: char) -> bool {
    unicode_ident::is_xid_continue(c)
}

/// Reads Rust source as [`Token`]s, skipping whitespace and comments. A clone reads ahead without
/// moving the original.
#[derive(Debug, Clone)]
struct Lexer<'s> {
    src: &'s str,
    pos: usize,
    line: usize,
}

impl<'s> Lexer<'s> {
    fn new(src: &'s str) -> Self {
        Lexer { src, pos: 0, line: 1 }
    }

    /// Starts at the first Rust token of a source file.
    fn source(src: &'s str) -> Self {
        let mut lexer = Self::new(src);
        lexer.pos = src.len() - src.strip_prefix('\u{feff}').unwrap_or(src).len();
        let start = &src[lexer.pos..];
        if let Some(after_marker) = start.strip_prefix("#!")
            && !starts_inner_attribute(after_marker)
        {
            let end = start.find('\n').map_or(src.len(), |offset| lexer.pos + offset + 1);
            lexer.advance(end);
        }
        lexer
    }

    fn byte(&self, at: usize) -> Option<u8> {
        self.src.as_bytes().get(at).copied()
    }

    fn char_at(&self, at: usize) -> Option<char> {
        self.src.get(at..).and_then(|rest| rest.chars().next())
    }

    /// The end of the identifier that starts at `at`.
    fn word_end(&self, at: usize) -> usize {
        self.src.get(at..).map_or(at, |rest| at + rest.find(|c: char| !continues_word(c)).unwrap_or(rest.len()))
    }

    /// Moves to `end`, counting the line breaks on the way.
    fn advance(&mut self, end: usize) {
        let end = end.clamp(self.pos, self.src.len());
        self.line += self.src.as_bytes().get(self.pos..end).map_or(0, |bytes| bytes.iter().filter(|&&b| b == b'\n').count());
        self.pos = end;
    }

    /// The end of the character literal, lifetime or label that starts with the `'` at `at`.
    fn quote_end(&self, at: usize) -> usize {
        let bytes = self.src.as_bytes();
        if bytes.get(at + 1) == Some(&b'\\') {
            // An escape such as `'\n'`, `'\''` or `'\u{1F600}'`: the literal ends at the next `'` on
            // the line after the escaped character.
            let from = at + 3;
            return bytes
                .get(from..)
                .and_then(|rest| rest.iter().take_while(|&&b| b != b'\n').position(|&b| b == b'\''))
                .map_or(at + 1, |p| from + p + 1);
        }
        match self.char_at(at + 1) {
            Some(c) if c != '\n' && bytes.get(at + 1 + c.len_utf8()) == Some(&b'\'') => at + 2 + c.len_utf8(),
            Some(c) if starts_word(c) => {
                let end = self.word_end(at + 1);
                // A raw lifetime, `'r#name`.
                if self.src.get(at + 1..end) == Some("r") && self.byte(end) == Some(b'#') && self.char_at(end + 1).is_some_and(starts_word) {
                    self.word_end(end + 1)
                } else {
                    end
                }
            }
            _ => at + 1,
        }
    }

    /// The token that starts with the identifier at `at`, as its kind and the range of its text: the
    /// identifier, a raw identifier, or a literal with a prefix (`b"`, `c"`, `r"`, `br"`, `cr"`,
    /// `r#"`, `b'`).
    fn word(&self, at: usize) -> (Kind, usize, usize) {
        let end = self.word_end(at);
        let bytes = self.src.as_bytes();
        let word = self.src.get(at..end).unwrap_or_default();
        match (word, bytes.get(end)) {
            ("b" | "c", Some(b'"')) => (Kind::Other, at, quoted_end(bytes, end)),
            ("b", Some(b'\'')) => (Kind::Other, at, self.quote_end(end)),
            ("r" | "br" | "cr", Some(b'"' | b'#')) => {
                if let Some(raw) = raw_string_end(bytes, end) {
                    (Kind::Other, at, raw)
                } else if word == "r" && self.char_at(end + 1).is_some_and(starts_word) {
                    (Kind::RawWord, end + 1, self.word_end(end + 1))
                } else {
                    (Kind::Word, at, end)
                }
            }
            _ => (Kind::Word, at, end),
        }
    }
}

/// What [`Lexer::next_lexed`] reads: a token, or a doc comment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lexed<'s> {
    Token(Token<'s>),
    /// A doc comment's text without its `///`, `//!`, `/**` or `/*!` and its closing `*/`, the
    /// line it starts on, and whether it is a block comment.
    Doc {
        text: &'s str,
        line: usize,
        block: bool,
    },
}

/// Whether the comment starting at `at` is emitted as a Rust doc comment.
fn is_doc_comment(bytes: &[u8], at: usize) -> bool {
    match (bytes.get(at + 1), bytes.get(at + 2), bytes.get(at + 3)) {
        (Some(b'/'), Some(b'/'), next) => next != Some(&b'/'),
        (Some(b'*'), Some(b'*'), next) => next != Some(&b'*') && next != Some(&b'/'),
        (Some(b'/' | b'*'), Some(b'!'), _) => true,
        _ => false,
    }
}

/// After an initial `#!`, only ordinary comments and Rust whitespace may precede
/// the `[` of an inner attribute. See https://doc.rust-lang.org/reference/shebang.html.
fn starts_inner_attribute(mut rest: &str) -> bool {
    loop {
        rest = rest.trim_start_matches(|c| matches!(c, '\t'..='\r' | ' ' | '\u{85}' | '\u{200e}' | '\u{200f}' | '\u{2028}' | '\u{2029}'));
        let bytes = rest.as_bytes();
        if bytes.starts_with(b"//") && !is_doc_comment(bytes, 0) {
            rest = rest.split_once('\n').map_or("", |(_, tail)| tail);
        } else if bytes.starts_with(b"/*") && !is_doc_comment(bytes, 0) {
            rest = &rest[block_comment_end(bytes, 0)..];
        } else {
            return rest.starts_with('[');
        }
    }
}

impl<'s> Lexer<'s> {
    /// The next token or doc comment. Other comments are skipped.
    fn next_lexed(&mut self) -> Option<Lexed<'s>> {
        loop {
            let at = self.pos;
            let line = self.line;
            let b = self.byte(at)?;
            let bytes = self.src.as_bytes();
            let (kind, start, end) = match b {
                // A line comment runs to the line break. `///` (not `////`) and `//!` are doc comments.
                b'/' if self.byte(at + 1) == Some(b'/') => {
                    let end = bytes.get(at..).and_then(|rest| rest.iter().position(|&c| c == b'\n')).map_or(bytes.len(), |p| at + p);
                    let doc = is_doc_comment(bytes, at);
                    self.advance(end);
                    if doc {
                        return Some(Lexed::Doc { text: self.src.get(at + 3..end).unwrap_or_default(), line, block: false });
                    }
                    continue;
                }
                b'/' if self.byte(at + 1) == Some(b'*') => {
                    let end = block_comment_end(bytes, at);
                    // `/**` (not `/***` or `/**/`) and `/*!` are doc comments.
                    let doc = is_doc_comment(bytes, at);
                    self.advance(end);
                    if doc {
                        let close = if bytes.get(end.saturating_sub(2)..end) == Some(b"*/") && end >= at + 5 { end - 2 } else { end };
                        return Some(Lexed::Doc { text: self.src.get(at + 3..close).unwrap_or_default(), line, block: true });
                    }
                    continue;
                }
                b'"' => (Kind::Other, at, quoted_end(bytes, at)),
                b'\'' => (Kind::Other, at, self.quote_end(at)),
                b'0'..=b'9' => (Kind::Other, at, number_end(bytes, at)),
                b'_' | b'a'..=b'z' | b'A'..=b'Z' => self.word(at),
                _ if b.is_ascii_punctuation() => (Kind::Punct, at, at + 1),
                _ if b.is_ascii() => {
                    self.advance(at + 1);
                    continue;
                }
                _ => match self.char_at(at) {
                    Some(c) if starts_word(c) => self.word(at),
                    Some(c) => {
                        self.advance(at + c.len_utf8());
                        continue;
                    }
                    None => return None,
                },
            };
            let text = self.src.get(start..end).unwrap_or_default();
            self.advance(end.max(at + 1));
            return Some(Lexed::Token(Token { kind, text, line }));
        }
    }
}

impl<'s> Iterator for Lexer<'s> {
    type Item = Token<'s>;

    /// The next token, skipping doc comments.
    fn next(&mut self) -> Option<Token<'s>> {
        loop {
            if let Lexed::Token(t) = self.next_lexed()? {
                return Some(t);
            }
        }
    }
}

/// The end of the block comment that starts at `at`, nested comments included.
fn block_comment_end(bytes: &[u8], at: usize) -> usize {
    let mut depth = 0usize;
    let mut i = at;
    while let Some(&b) = bytes.get(i) {
        match (b, bytes.get(i + 1)) {
            (b'/', Some(b'*')) => {
                depth += 1;
                i += 2;
            }
            (b'*', Some(b'/')) => {
                depth = depth.saturating_sub(1);
                i += 2;
                if depth == 0 {
                    return i;
                }
            }
            _ => i += 1,
        }
    }
    bytes.len()
}

/// The end of the quoted literal whose opening `"` is at `at`: just after the closing `"`, or the
/// end of the text when there is none. A `\` escapes the byte after it.
fn quoted_end(bytes: &[u8], at: usize) -> usize {
    let mut i = at + 1;
    while let Some(&b) = bytes.get(i) {
        match b {
            b'\\' => i += 2,
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

/// The end of the raw string literal whose `#`s or opening `"` start at `at`, just after its `r`,
/// `br` or `cr`, or `None` when the text there does not open one.
fn raw_string_end(bytes: &[u8], at: usize) -> Option<usize> {
    let hashes = bytes.get(at..)?.iter().take_while(|&&b| b == b'#').count();
    if bytes.get(at + hashes) != Some(&b'"') {
        return None;
    }
    let mut i = at + hashes + 1;
    while let Some(&b) = bytes.get(i) {
        if b == b'"' && bytes.get(i + 1..i + 1 + hashes).is_some_and(|h| h.iter().all(|&c| c == b'#')) {
            return Some(i + 1 + hashes);
        }
        i += 1;
    }
    Some(bytes.len())
}

/// The end of the number literal that starts at `at`, its suffix included.
fn number_end(bytes: &[u8], at: usize) -> usize {
    let mut i = at;
    while let Some(&b) = bytes.get(i) {
        if b.is_ascii_alphanumeric() || b == b'_' || (b == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            i += 1;
        } else {
            break;
        }
    }
    i
}

/// What the check reads from one Rust file.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Scan<'s> {
    /// Each use of `unsafe` code, at most one per line, with the word that marks it: the `unsafe`
    /// keyword, `global_asm`, or one of [`UNSAFE_ATTRIBUTES`] in an attribute.
    pub uses: Vec<(usize, &'s str)>,
    /// The doc comment lines reported when read as Rust code outside inline code spans, at most
    /// once per line: `unsafe` followed by `{`, `fn`, `impl`, `trait`, `extern`, `static`, `mod` or
    /// `auto`, or `#[unsafe(`, `global_asm`, `naked_asm` or one of [`UNSAFE_ATTRIBUTES`]. Rustdoc
    /// compiles doc tests without the crate's lints.
    pub doc_tests: Vec<usize>,
    /// Each place where an attribute relaxes one of [`GUARD_LINTS`], one per lint level that names
    /// it.
    pub relaxed: Vec<Relaxed<'s>>,
    /// The lines of the raw pointers: the types `*const T` and `*mut T`, `&raw const` and
    /// `&raw mut`, and the words `addr_of` and `addr_of_mut`.
    pub raw_pointers: Vec<usize>,
    /// The lines of the unrestricted `pub` keywords, at most one per line.
    pub public_items: Vec<usize>,
    /// The lines of `macro_rules!`, at most one per line.
    pub macro_rules: Vec<usize>,
    /// The lines of `include!`, at most one per line.
    pub includes: Vec<usize>,
    /// The lines of the `path` attributes, `#[path = "..."]` and `#[cfg_attr(..., path = "...")]`.
    pub paths: Vec<usize>,
    /// The names of the file modules declared at the top level of the file, `mod <name>;` with any
    /// attributes and visibility.
    pub modules: Vec<&'s str>,
}

/// An attribute that relaxes one of [`GUARD_LINTS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Relaxed<'s> {
    /// The line of the lint's name.
    pub line: usize,
    /// `allow`, `warn` or `expect`.
    pub level: &'s str,
    /// The lint or lint group, as [`GUARD_LINTS`] spells it.
    pub lint: &'static str,
    /// An inner attribute, `#![...]`.
    pub inner: bool,
    /// An allowance written directly on the item, outside `cfg_attr`.
    pub direct: bool,
    /// The file module the attribute is on, when it is an outer attribute of the item
    /// `[pub[(...)]] mod <name>;` at the top level of the file: the name, and whether the
    /// declaration has a visibility (`pub` or `pub(...)`).
    pub module: Option<(&'s str, bool)>,
}

/// Reads the Rust file `source`.
pub fn scan(source: &str) -> Scan<'_> {
    let mut out = scan_tokens(source);
    out.doc_tests = doc_test_uses(source);
    out
}

/// Reads the tokens of the Rust file `source`, leaving [`Scan::doc_tests`] empty.
fn scan_tokens(source: &str) -> Scan<'_> {
    let mut out = Scan::default();
    let mut lexer = Lexer::source(source);
    let mut depth = 0usize;
    // The depth of `(` and `[` groups outside attributes, such as a macro's arguments.
    let mut groups = 0usize;
    let mut prev: Option<Token<'_>> = None;
    let mut prev2: Option<Token<'_>> = None;
    // The item of the last run of outer attributes that was read ahead: where the item starts, and
    // the module it declares. The other attributes of the run are on the same item.
    let mut item: Option<(usize, Option<(&str, bool)>)> = None;
    while let Some(t) = lexer.next() {
        if t.is_punct("#") {
            let mut ahead = lexer.clone();
            let mut open = ahead.next();
            let inner = open.is_some_and(|o| o.is_punct("!"));
            if inner {
                open = ahead.next();
            }
            if open.is_some_and(|o| o.is_punct("[")) {
                lexer = ahead;
                let relaxing = attribute(&mut lexer, &mut out.uses, &mut out.paths);
                if !relaxing.is_empty() {
                    let module = if inner || depth > 0 || groups > 0 {
                        None
                    } else {
                        match item {
                            Some((start, module)) if lexer.pos <= start => module,
                            _ => {
                                let (start, module) = declared_module(lexer.clone());
                                item = Some((start, module));
                                module
                            }
                        }
                    };
                    out.relaxed.extend(relaxing.into_iter().map(|(line, level, lint, direct)| Relaxed { line, level, lint, inner, direct, module }));
                }
                prev = None;
                prev2 = None;
                continue;
            }
        }
        let bang = || lexer.clone().next().is_some_and(|n| n.is_punct("!"));
        match (t.kind, t.text) {
            (Kind::Punct, "{") => depth += 1,
            (Kind::Punct, "}") => depth = depth.saturating_sub(1),
            (Kind::Word, "pub") if !restricted_visibility(lexer.clone()) => out.public_items.push(t.line),
            (Kind::Punct, "(" | "[") => groups += 1,
            (Kind::Punct, ")" | "]") => groups = groups.saturating_sub(1),
            (Kind::Word, "mod") if depth == 0 && groups == 0 => {
                let mut ahead = lexer.clone();
                if let (Some(name), Some(end)) = (ahead.next(), ahead.next())
                    && name.is_name()
                    && end.is_punct(";")
                {
                    out.modules.push(name.text);
                }
            }
            (Kind::Word, "unsafe") | (Kind::Word | Kind::RawWord, "global_asm") => out.uses.push((t.line, t.text)),
            // `* const {` multiplies by an inline const block.
            (Kind::Word, "const") if prev.is_some_and(|p| p.is_punct("*")) && lexer.clone().next().is_some_and(|n| n.is_punct("{")) => {}
            (Kind::Word, "const" | "mut") if prev.is_some_and(|p| p.is_punct("*")) => out.raw_pointers.push(t.line),
            (Kind::Word, "const" | "mut") if prev.is_some_and(|p| p.is_word("raw")) && prev2.is_some_and(|p| p.is_punct("&")) => {
                out.raw_pointers.push(t.line);
            }
            (Kind::Word | Kind::RawWord, "addr_of" | "addr_of_mut") => out.raw_pointers.push(t.line),
            (Kind::Word | Kind::RawWord, "macro_rules") if bang() => out.macro_rules.push(t.line),
            (Kind::Word | Kind::RawWord, "include") if bang() => out.includes.push(t.line),
            _ => {}
        }
        prev2 = prev;
        prev = Some(t);
    }
    out.uses.dedup_by_key(|(line, _)| *line);
    out.raw_pointers.dedup();
    out.public_items.dedup();
    out.macro_rules.dedup();
    out.includes.dedup();
    out
}

/// The tool of the lint name that follows `recent`, the three tokens before it with the latest
/// first: `clippy` for `clippy::<name>`, and `None` for a name without a tool.
fn lint_tool<'s>(recent: &[Option<Token<'s>>; 3]) -> Option<&'s str> {
    match recent {
        [Some(c1), Some(c2), Some(tool)] if c1.is_punct(":") && c2.is_punct(":") && tool.is_name() => Some(tool.text),
        _ => None,
    }
}

/// The entry of [`GUARD_LINTS`] for the lint `name` with the tool `tool`, compared without case.
fn guard_lint(tool: Option<&str>, name: &str) -> Option<&'static str> {
    GUARD_LINTS.iter().copied().find(|lint| match lint.split_once("::") {
        Some((t, l)) => tool == Some(t) && name.eq_ignore_ascii_case(l),
        // `unsafe_code` is counted with any tool before it, as rustc's own lints have none.
        None => (tool.is_none() || *lint == "unsafe_code") && name.eq_ignore_ascii_case(lint),
    })
}

/// Reads an attribute after its `[`, up to and including its `]`: adds the uses of `unsafe` code in
/// it to `uses` and the lines of `path` attributes to `paths`, and gives the line, level and lint of
/// each of [`GUARD_LINTS`] it relaxes.
fn attribute<'s>(lexer: &mut Lexer<'s>, uses: &mut Vec<(usize, &'s str)>, paths: &mut Vec<usize>) -> Vec<(usize, &'s str, &'static str, bool)> {
    let mut brackets = 1usize;
    // The name before each open `(`, such as the lint level whose list it is.
    let mut calls: Vec<&'s str> = Vec::new();
    let mut prev: Option<Token<'s>> = None;
    // The three tokens before the current one, the latest first.
    let mut recent: [Option<Token<'s>>; 3] = [None; 3];
    let mut relaxed = Vec::new();
    for t in lexer.by_ref() {
        match t.kind {
            Kind::Punct => match t.text {
                "[" => brackets += 1,
                "]" => {
                    brackets -= 1;
                    if brackets == 0 {
                        break;
                    }
                }
                "(" => calls.push(prev.filter(Token::is_name).map_or("", |p| p.text)),
                ")" => {
                    calls.pop();
                }
                "=" => {
                    if let Some(p) = prev.filter(|p| p.is_name() && p.text == "path")
                        && calls.last().is_none_or(|call| *call == "cfg_attr")
                    {
                        paths.push(p.line);
                    }
                }
                _ => {}
            },
            Kind::Word if t.text == "unsafe" => uses.push((t.line, t.text)),
            Kind::Word | Kind::RawWord => {
                if UNSAFE_ATTRIBUTES.contains(&t.text) {
                    uses.push((t.line, t.text));
                }
                if let Some(lint) = guard_lint(lint_tool(&recent), t.text)
                    && let Some(level) = calls.last().copied().filter(|level| RELAXING.contains(level))
                {
                    relaxed.push((t.line, level, lint, brackets == 1 && calls.len() == 1));
                }
            }
            Kind::Other => {}
        }
        prev = Some(t);
        recent = [Some(t), recent[0], recent[1]];
    }
    relaxed
}

/// Reads every doc comment line as Rust code outside inline code spans. Reports `unsafe` followed
/// by `{`, `fn`, `impl`, `trait`, `extern`, `static`, `mod` or `auto`, or `#[unsafe(`, `global_asm`,
/// `naked_asm` or one of [`UNSAFE_ATTRIBUTES`]. Rustdoc compiles doc tests without the crate's lints.
/// Tries plain text, a string, and at most eight block comment depths and distinct raw string hash
/// counts per line. Searches at most 64 following lines and 64 KiB of joined text after `unsafe`.
/// Reports conservatively when more start states or following doc text exceed these bounds.
fn doc_test_uses(source: &str) -> Vec<usize> {
    let mut lines = Vec::new();
    let mut lexer = Lexer::source(source);
    while let Some(lexed) = lexer.next_lexed() {
        if let Lexed::Doc { text, line, block } = lexed {
            if block {
                lines.extend(text.split('\n').enumerate().map(|(i, part)| (line + i, without_inline_spans(part.strip_suffix('\r').unwrap_or(part)))));
            } else {
                lines.push((line, without_inline_spans(text.strip_suffix('\r').unwrap_or(text))));
            }
        }
    }
    let mut out = Vec::new();
    for (i, (number, line)) in lines.iter().enumerate() {
        let uses = |mut text: String| {
            text.push_str(line);
            doc_line_uses(&text, &lines[i + 1..])
        };
        let comments = line.matches("*/").take(MAX_DOC_STATES + 1).count();
        let mut hashes = BTreeSet::new();
        if doc_line_uses(line, &lines[i + 1..])
            || uses("\"".to_owned())
            || comments > MAX_DOC_STATES
            || (1..=comments).any(|depth| uses("/*".repeat(depth)))
            || line
                .split('"')
                .skip(1)
                .map(|rest| rest.bytes().take_while(|&b| b == b'#').count())
                .chain(line.contains('"').then_some(0))
                .any(|count| hashes.insert(count) && (hashes.len() > MAX_DOC_STATES || uses(format!("r{}\"", "#".repeat(count)))))
        {
            out.push(*number);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Removes same-line backtick spans holding no quote or slash. A backtick in Rust code occurs
/// only in a literal or comment, so these spans lie inside one literal or comment, or are prose.
fn without_inline_spans(line: &str) -> String {
    let mut runs = Vec::new();
    let mut pos = 0;
    while let Some(offset) = line[pos..].find('`') {
        let start = pos + offset;
        let len = line[start..].bytes().take_while(|&b| b == b'`').count();
        runs.push((start, len, None));
        pos = start + len;
    }
    // Index the next run of each length so unmatched runs do not rescan the remaining text.
    let mut later = BTreeMap::new();
    for (index, (_, len, next)) in runs.iter_mut().enumerate().rev() {
        *next = later.insert(*len, index);
    }
    let mut out = String::new();
    let mut index = 0;
    pos = 0;
    while let Some(&(start, len, next)) = runs.get(index) {
        out.push_str(&line[pos..start]);
        if let Some(close) = next {
            let at = runs[close].0;
            if line[start + len..at].contains(['"', '\'', '/']) {
                out.push_str(&line[start..at + len]);
            }
            pos = at + len;
            index = close + 1;
        } else {
            out.push_str(&line[start..start + len]);
            pos = start + len;
            index += 1;
        }
    }
    out.push_str(&line[pos..]);
    out
}

/// Whether one lexing of a doc line holds unsafe code, reading following lines after a final
/// `unsafe`.
fn doc_line_uses(text: &str, following: &[(usize, String)]) -> bool {
    let follows_unsafe = |after: Token<'_>| {
        after.is_punct("{") || (after.kind == Kind::Word && matches!(after.text, "fn" | "impl" | "trait" | "extern" | "static" | "mod" | "auto"))
    };
    let mut lexer = Lexer::new(text).enumerate().peekable();
    let mut bracket = false;
    while let Some((index, token)) = lexer.next() {
        if token.is_name() && (matches!(token.text, "global_asm" | "naked_asm") || UNSAFE_ATTRIBUTES.contains(&token.text)) {
            return true;
        }
        if token.is_word("unsafe")
            && (bracket
                || lexer.peek().map(|(_, after)| *after).map_or_else(
                    || {
                        if following.is_empty() {
                            return false;
                        }
                        if text.len() >= MAX_FOLLOWER_BYTES {
                            return true;
                        }
                        let mut joined = text.to_owned();
                        for (offset, (_, line)) in following.iter().enumerate() {
                            if offset >= MAX_FOLLOWER_LINES || line.len() >= MAX_FOLLOWER_BYTES - joined.len() {
                                return true;
                            }
                            joined.push('\n');
                            joined.push_str(line);
                            if let Some(after) =
                                Lexer::new(&joined).skip(index + 1).find(|t| t.kind != Kind::Punct || !matches!(t.text, "#" | ">" | "*" | "/"))
                            {
                                return follows_unsafe(after);
                            }
                        }
                        false
                    },
                    follows_unsafe,
                ))
        {
            return true;
        }
        bracket = token.is_punct("[");
    }
    false
}

/// Whether the tokens after `pub` form a restriction, rather than a parenthesized field type.
fn restricted_visibility(mut lexer: Lexer<'_>) -> bool {
    if !lexer.next().is_some_and(|t| t.is_punct("(")) {
        return false;
    }
    match lexer.next().filter(|token| token.kind == Kind::Word).map(|token| token.text) {
        Some("crate" | "super" | "self") => lexer.next().is_some_and(|t| t.is_punct(")")),
        Some("in") => loop {
            if !lexer.next().is_some_and(|t| t.is_name()) {
                return false;
            }
            match lexer.next() {
                Some(token) if token.is_punct(")") => return true,
                Some(token) if token.is_punct(":") && lexer.next().is_some_and(|t| t.is_punct(":")) => {}
                _ => return false,
            }
        },
        _ => false,
    }
}

/// The item after the outer attribute that `lexer` has just read, skipping the item's other outer
/// attributes: where the item starts, and its module when the item is `[pub[(...)]] mod <name>;`.
/// The module's flag is whether the declaration has a visibility.
fn declared_module(mut lexer: Lexer<'_>) -> (usize, Option<(&str, bool)>) {
    let mut start = lexer.pos;
    let mut t = lexer.next();
    while t.is_some_and(|t| t.is_punct("#")) {
        if !lexer.next().is_some_and(|open| open.is_punct("[")) {
            return (start, None);
        }
        let mut brackets = 1usize;
        for u in lexer.by_ref() {
            if u.is_punct("[") {
                brackets += 1;
            } else if u.is_punct("]") {
                brackets -= 1;
                if brackets == 0 {
                    break;
                }
            }
        }
        start = lexer.pos;
        t = lexer.next();
    }
    let mut public = false;
    if t.is_some_and(|t| t.is_word("pub")) {
        public = true;
        let restricted = restricted_visibility(lexer.clone());
        t = lexer.next();
        if restricted {
            // `pub(crate)`, `pub(super)`, `pub(self)` or `pub(in <path>)`.
            loop {
                match lexer.next() {
                    Some(u) if u.is_punct(")") => break,
                    Some(u) if u.is_name() || u.is_punct(":") => {}
                    _ => return (start, None),
                }
            }
            t = lexer.next();
        }
    }
    let module = match (t, lexer.next(), lexer.next()) {
        (Some(m), Some(name), Some(end)) if m.is_word("mod") && name.is_name() && end.is_punct(";") => Some((name.text, public)),
        _ => None,
    };
    (start, module)
}

/// A lint's setting in a `[lints]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Setting {
    level: String,
    priority: i64,
}

impl fmt::Display for Setting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.priority == 0 { write!(f, "\"{}\"", self.level) } else { write!(f, "{{ level = \"{}\", priority = {} }}", self.level, self.priority) }
    }
}

/// A lint of a `[lints]` or `[workspace.lints]` table: the tool, the lint's name in lowercase with
/// `-` read as `_`, and its setting, or `None` for a value that is not a level.
type Lint = (String, String, Option<Setting>);

/// The lints of the `[lints]` or `[workspace.lints]` table `table`.
fn lints_of(table: Option<&Item>) -> Result<Vec<Lint>, String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let Some(tools) = table.and_then(Item::as_table_like) else { return Ok(out) };
    for (tool, lints) in tools.iter() {
        let Some(lints) = lints.as_table_like() else { continue };
        for (lint, value) in lints.iter() {
            let lint = lint.replace('-', "_").to_ascii_lowercase();
            if !seen.insert((tool, lint.clone())) {
                return Err(format!("duplicate lint `{tool}.{lint}`"));
            }
            let setting = match value.as_str() {
                Some(level) => Some(Setting { level: level.to_owned(), priority: 0 }),
                None => value.get("level").and_then(Item::as_str).and_then(|level| {
                    let priority = match value.get("priority") {
                        None => Some(0),
                        Some(p) => p.as_integer(),
                    };
                    priority.map(|priority| Setting { level: level.to_owned(), priority })
                }),
            };
            out.push((tool.to_owned(), lint, setting));
        }
    }
    Ok(out)
}

/// A listed module whose crate is a `shellcraft` member with a library.
struct Module<'a> {
    listed: &'a Listed,
    /// Its path without the extension, relative to the workspace root: `<base>.rs` or
    /// `<base>/mod.rs` is its file, and the files below `<base>/` are its submodules.
    base: String,
    /// The files of its parent module, one of which declares it.
    parents: Vec<String>,
    /// The modules on its path from the library root, outermost first: each one's name, the files
    /// of its own parent module, one of which declares it with `mod <name>;`, and whether one does.
    ancestors: Vec<(String, Vec<String>, bool)>,
    has_file: bool,
    declared: bool,
}

impl Module<'_> {
    /// Whether `path` is the module's own file.
    fn is_file(&self, path: &str) -> bool {
        path.strip_prefix(self.base.as_str()).is_some_and(|rest| rest == ".rs" || rest == "/mod.rs")
    }

    /// Whether `path` is the module's own file or one below its folder. Cargo target roots
    /// are separate source entry points.
    fn contains(&self, path: &str, target_roots: &BTreeSet<&str>) -> bool {
        !target_roots.contains(path) && path.strip_prefix(self.base.as_str()).is_some_and(|rest| rest == ".rs" || rest.starts_with('/'))
    }
}

/// `rest` inside the folder `dir`, with `/` between them.
fn join(dir: &str, rest: &str) -> String {
    if dir.is_empty() { rest.to_owned() } else { format!("{dir}/{rest}") }
}

/// The rules over the workspace manifest's text, the allowlist `listed`, the `members` and the Rust
/// files `sources`.
pub fn check(workspace_manifest: &str, listed: &[Listed], members: &[Member], sources: &[Source]) -> Vec<String> {
    let mut problems = Vec::new();
    let workspace_lints = match Document::parse(workspace_manifest) {
        Ok(doc) => match lints_of(doc.get("workspace").and_then(|w| w.get("lints"))) {
            Ok(lints) => lints,
            Err(e) => {
                problems.push(format!("Cargo.toml: {e}"));
                Vec::new()
            }
        },
        Err(e) => {
            problems.push(format!("Cargo.toml is not valid TOML: {e}"));
            Vec::new()
        }
    };
    if !workspace_lints.iter().any(|(tool, lint, s)| tool == "rust" && lint == "unsafe_code" && s.as_ref().is_some_and(|s| s.level == "forbid")) {
        problems.push("Cargo.toml: [workspace.lints.rust] does not set `unsafe_code = \"forbid\"`".to_owned());
    }
    let mut modules = modules(listed, members, &mut problems);
    for m in members {
        let holds = modules.iter().any(|md| md.listed.krate == m.name);
        problems.extend(check_lints(m, holds, &workspace_lints));
    }
    let target_roots = members.iter().flat_map(|member| member.roots.iter().map(String::as_str)).collect();
    for s in sources {
        check_source(s, members, &target_roots, &mut modules, &mut problems);
    }
    for md in &modules {
        if !md.has_file {
            problems.push(format!(
                "AGENTS.md › `unsafe` lists `{}`, but neither {}.rs nor {}/mod.rs is among the files read",
                md.listed, md.base, md.base
            ));
        } else if !md.declared {
            problems.push(format!(
                "AGENTS.md › `unsafe` lists `{}`, but no `#[allow(unsafe_code)] mod {};` declares it in {}",
                md.listed,
                md.listed.name(),
                md.parents.join(" or ")
            ));
        } else {
            for (name, parents, _) in md.ancestors.iter().filter(|(_, _, declared)| !declared) {
                problems.push(format!(
                    "AGENTS.md › `unsafe` lists `{}`, but no `mod {name};` in {} declares its parent module `{name}`",
                    md.listed,
                    parents.join(" or ")
                ));
            }
        }
    }
    problems
}

/// The listed modules whose crate is a `shellcraft` member with a library. Any other row adds a
/// problem.
fn modules<'a>(listed: &'a [Listed], members: &[Member], problems: &mut Vec<String>) -> Vec<Module<'a>> {
    let mut out = Vec::new();
    for l in listed {
        if l.krate != "shellcraft" && !l.krate.starts_with("shellcraft-") {
            problems
                .push(format!("AGENTS.md › `unsafe` lists `{l}`; only a `shellcraft` crate may hold `unsafe` code, and a craft crate holds none"));
            continue;
        }
        let Some(member) = members.iter().find(|m| m.name == l.krate) else {
            problems.push(format!("AGENTS.md › `unsafe` lists `{l}`, but no workspace member is called `{}`", l.krate));
            continue;
        };
        let Some(lib) = &member.lib else {
            problems.push(format!("AGENTS.md › `unsafe` lists `{l}`, but `{}` has no library target", l.krate));
            continue;
        };
        // A crate root's modules are in its own folder, as a `mod.rs` file's are.
        let dir = lib.rsplit_once('/').map_or("", |(dir, _)| dir);
        let base = join(dir, &l.path.join("/"));
        // The files of the module at `path`, or the library root for the empty path.
        let files_of = |path: &[String]| {
            if path.is_empty() {
                vec![lib.clone()]
            } else {
                let base = join(dir, &path.join("/"));
                vec![format!("{base}.rs"), format!("{base}/mod.rs")]
            }
        };
        let outer = l.path.split_last().map_or(&[][..], |(_, outer)| outer);
        let parents = files_of(outer);
        let ancestors = outer.iter().enumerate().map(|(i, name)| (name.clone(), files_of(&outer[..i]), false)).collect();
        out.push(Module { listed: l, base, parents, ancestors, has_file: false, declared: false });
    }
    out
}

/// The lint rules for the member `m`: it uses the workspace lints, or, when it `holds` a listed
/// module, it sets [`EXCEPTION_LINTS`] and copies each of the `workspace` lints.
fn check_lints(m: &Member, holds: bool, workspace: &[Lint]) -> Vec<String> {
    let name = &m.name;
    let doc = match Document::parse(m.manifest.as_str()) {
        Ok(doc) => doc,
        Err(e) => return vec![format!("`{name}`: Cargo.toml is not valid TOML: {e}")],
    };
    let lints = doc.get("lints");
    let own = match lints_of(lints) {
        Ok(own) => own,
        Err(e) => return vec![format!("`{name}`: Cargo.toml: {e}")],
    };
    let inherits = lints.and_then(|l| l.get("workspace")).and_then(Item::as_bool) == Some(true);
    match (holds, inherits) {
        (false, true) => Vec::new(),
        (false, false) => vec![format!(
            "`{name}` does not use the workspace lints (`[lints] workspace = true`); only a crate that holds a module listed in AGENTS.md › `unsafe` sets its own"
        )],
        (true, true) => vec![format!(
            "`{name}` holds a module listed in AGENTS.md › `unsafe`, and a crate that holds one sets its own lints instead of `[lints] workspace = true`"
        )],
        (true, false) => {
            let setting = |tool: &str, lint: &str| own.iter().find(|(t, l, _)| t == tool && l == lint).map(|(_, _, s)| s.clone());
            let mut problems = Vec::new();
            for &(tool, lint, levels) in EXCEPTION_LINTS {
                if !setting(tool, lint).flatten().is_some_and(|s| levels.contains(&s.level.as_str())) {
                    problems.push(format!("`{name}`: [lints.{tool}] does not set `{lint} = \"{}\"`", levels.first().copied().unwrap_or_default()));
                }
            }
            // A lint group set to a relaxing level can override the lints above, whatever its priority.
            for (tool, lint, value) in &own {
                let group = guard_lint((tool != "rust").then_some(tool.as_str()), lint).filter(|g| *g != "unsafe_code");
                if let (Some(group), Some(level)) = (group, value.as_ref().map(|s| s.level.as_str()).filter(|l| RELAXING.contains(l)))
                    && !EXCEPTION_LINTS.iter().any(|(t, l, _)| t == tool && l == lint)
                {
                    problems.push(format!("`{name}`: [lints.{tool}] sets `{lint}` to `{level}`, which relaxes `{group}` or a lint it holds"));
                }
            }
            for (tool, lint, value) in workspace {
                if EXCEPTION_LINTS.iter().any(|(t, l, _)| t == tool && l == lint) {
                    continue;
                }
                if setting(tool, lint).as_ref() != Some(value) {
                    let shown = value.as_ref().map_or_else(|| "its setting".to_owned(), ToString::to_string);
                    problems.push(format!("`{name}`: [lints.{tool}] does not copy the workspace's `{lint} = {shown}`"));
                }
            }
            problems
        }
    }
}

/// The member whose folder holds the file `path`: the one with the longest folder.
fn owner_of<'m>(members: &'m [Member], path: &str) -> Option<&'m Member> {
    members
        .iter()
        .filter(|m| m.dir.as_deref().is_some_and(|dir| dir.is_empty() || path.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'))))
        .max_by_key(|m| m.dir.as_deref().map_or(0, str::len))
}

/// The rules for the Rust file `s`. Marks each listed module whose file or declaration it is.
fn check_source(s: &Source, members: &[Member], target_roots: &BTreeSet<&str>, modules: &mut [Module<'_>], problems: &mut Vec<String>) {
    let path = s.path.as_str();
    let owner = owner_of(members, path).map(|m| m.name.as_str());
    let listed_module = modules.iter().position(|md| owner == Some(md.listed.krate.as_str()) && md.contains(path, target_roots));
    for md in modules.iter_mut() {
        if owner == Some(md.listed.krate.as_str()) && md.is_file(path) {
            md.has_file = true;
        }
    }
    let scan = scan(&s.text);
    for md in modules.iter_mut().filter(|md| owner == Some(md.listed.krate.as_str())) {
        for (name, parents, declared) in &mut md.ancestors {
            if scan.modules.contains(&name.as_str()) && parents.iter().any(|p| p == path) {
                *declared = true;
            }
        }
    }
    if listed_module.is_none() {
        for (line, word) in &scan.uses {
            problems.push(format!("{path}:{line}: `{word}` outside the modules listed in AGENTS.md › `unsafe`"));
        }
    }
    for line in &scan.doc_tests {
        problems.push(format!("{path}:{line}: `unsafe` code in a doc test, which the crate's lints do not cover"));
    }
    for r in &scan.relaxed {
        if r.lint != "unsafe_code" {
            problems.push(format!("{path}:{}: `{}({})` relaxes a lint that AGENTS.md › `unsafe` requires", r.line, r.level, r.lint));
            continue;
        }
        let declared = match r.module {
            Some((name, public)) => modules
                .iter_mut()
                .find(|md| owner == Some(md.listed.krate.as_str()) && md.listed.name() == name && md.parents.iter().any(|p| p == path))
                .map(|md| (md, public)),
            None => None,
        };
        match declared {
            Some((md, public)) => {
                md.declared |= r.direct;
                if r.level != "allow" {
                    problems.push(format!(
                        "{path}:{}: `{}(unsafe_code)` on the declaration of `{}`; a listed module is declared with `#[allow(unsafe_code)]`",
                        r.line, r.level, md.listed
                    ));
                } else if public {
                    problems.push(format!("{path}:{}: `{}` is declared with `pub`; a listed module is private", r.line, md.listed));
                }
            }
            None => problems
                .push(format!("{path}:{}: `{}(unsafe_code)` outside the declaration of a module listed in AGENTS.md › `unsafe`", r.line, r.level)),
        }
    }
    let holds = modules.iter().any(|md| owner == Some(md.listed.krate.as_str()));
    if holds {
        for line in &scan.paths {
            problems.push(format!(
                "{path}:{line}: a `path` attribute in a crate that holds a module listed in AGENTS.md › `unsafe`; its modules use their default files"
            ));
        }
    }
    if let Some(md) = listed_module.map(|index| &modules[index]) {
        for line in &scan.public_items {
            problems.push(format!(
                "{path}:{line}: a plain `pub` in `{}`; its items, fields and methods are at most `pub(crate)`, so no `pub use` can export them",
                md.listed
            ));
        }
        for line in &scan.macro_rules {
            problems.push(format!("{path}:{line}: `macro_rules!` in `{}`", md.listed));
        }
    }
    if listed_module.is_some() || !holds {
        return;
    }
    for line in &scan.raw_pointers {
        problems.push(format!("{path}:{line}: a raw pointer outside the modules listed in AGENTS.md › `unsafe`"));
    }
    for line in &scan.includes {
        problems.push(format!(
            "{path}:{line}: `include!` outside the modules listed in AGENTS.md › `unsafe`, in a crate that holds one; the check does not read the included file"
        ));
    }
}

/// The rustc flags that lower lint levels, which can relax `unsafe_code`.
const LOWERING_FLAGS: &[&str] = &["-A", "-W", "--allow", "--warn", "--force-warn", "--cap-lints"];

/// Whether `path` is a Cargo configuration file: `.cargo/config.toml` or `.cargo/config` in any
/// folder.
fn is_cargo_config(path: &str) -> bool {
    [".cargo/config.toml", ".cargo/config"].iter().any(|name| path == *name || path.strip_suffix(name).is_some_and(|dir| dir.ends_with('/')))
}

/// The rules for the Cargo configuration file `config`: no `rustflags` or `rustdocflags` value, in
/// any table, holds a flag that lowers lint levels ([`LOWERING_FLAGS`]).
fn check_cargo_config(config: &Source) -> Vec<String> {
    let doc = match Document::parse(config.text.as_str()) {
        Ok(doc) => doc,
        Err(e) => return vec![format!("{}: not valid TOML: {e}", config.path)],
    };
    let mut problems = Vec::new();
    let mut tables: Vec<(String, &dyn toml_edit::TableLike)> = vec![(String::new(), doc.as_table() as &dyn toml_edit::TableLike)];
    while let Some((at, table)) = tables.pop() {
        for (key, item) in table.iter() {
            let name = if at.is_empty() { key.to_owned() } else { format!("{at}.{key}") };
            if let Some(inner) = item.as_table_like() {
                tables.push((name, inner));
                continue;
            }
            if key != "rustflags" && key != "rustdocflags" {
                continue;
            }
            let flags: Vec<&str> = match (item.as_str(), item.as_array()) {
                (Some(text), _) => text.split_whitespace().collect(),
                (None, Some(list)) => list.iter().filter_map(|v| v.as_str()).collect(),
                _ => Vec::new(),
            };
            for flag in flags.into_iter().filter(|f| LOWERING_FLAGS.iter().any(|l| f.starts_with(l))) {
                problems.push(format!("{}: `{flag}` in `{name}` lowers lint levels, which can relax `unsafe_code`", config.path));
            }
        }
    }
    problems
}

/// What reading a listed file gave.
enum Contents {
    Text(String),
    /// A file the check could not read, with the reason.
    Problem(String),
    /// Not a file on disk: deleted and not staged yet, or a folder.
    Missing,
}

/// Reads the listed file `f` under `root`, up to [`MAX_SOURCE_BYTES`]. A symbolic link, or a file
/// below a folder that is one, is a problem and is not followed.
fn read_source(root: &Path, f: &layers::GitFile) -> Result<Contents, String> {
    let relative = Path::new(&f.path);
    let path = root.join(relative);
    let link_problem = || Contents::Problem(format!("{}: a symbolic link or below one, which the unsafe check does not follow", f.path));
    // From the workspace root outward, so no probe goes through a link.
    let mut sofar = std::path::PathBuf::new();
    if relative.parent().into_iter().flat_map(Path::components).any(|part| {
        sofar.push(part);
        std::fs::symlink_metadata(root.join(&sofar)).is_ok_and(|m| m.is_symlink())
    }) {
        return Ok(link_problem());
    }
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && f.sparse => {
            return Err(format!("{} is not checked out (sparse checkout), so the unsafe check cannot read it", path.display()));
        }
        // Deleted, or below a folder that is now a file, until the change is staged.
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => return Ok(Contents::Missing),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    if f.link || meta.is_symlink() {
        return Ok(link_problem());
    }
    if !meta.is_file() {
        return Ok(Contents::Missing);
    }
    let too_large = || Contents::Problem(format!("{}: larger than {} MiB, the most the unsafe check reads", f.path, MAX_SOURCE_BYTES >> 20));
    if meta.len() > MAX_SOURCE_BYTES as u64 {
        return Ok(too_large());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&path)
        .and_then(|file| file.take(MAX_SOURCE_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    if bytes.len() > MAX_SOURCE_BYTES {
        return Ok(too_large());
    }
    Ok(match String::from_utf8(bytes) {
        Ok(text) => Contents::Text(text),
        Err(_) => Contents::Problem(format!("{}: not UTF-8, so the unsafe check cannot read it", f.path)),
    })
}

/// Every rule over the workspace at `root`: the number of Rust files read and the problems found.
fn check_workspace(root: &Path) -> Result<(usize, Vec<String>), String> {
    let read = |path: &Path| std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()));
    let listed = parse_table(&read(&root.join("AGENTS.md"))?)?;
    let workspace_manifest = read(&root.join("Cargo.toml"))?;
    let metadata = workspace::metadata(root)?;
    let mut members = members(&metadata)?;
    for m in &mut members {
        m.manifest = read(Path::new(&m.manifest_path))?;
    }
    let files = layers::git_files(root, &layers::output_dirs(&metadata)?)?;
    let mut unread = Vec::new();
    // Each target's root file is one of the files the check reads.
    let paths: BTreeSet<&str> = files.iter().filter(|f| !f.submodule).map(|f| f.path.as_str()).collect();
    for m in &members {
        for r in m.roots.iter().filter(|r| !paths.contains(r.as_str())) {
            unread.push(format!("`{}`: {r} is not among the files Git tracks or would add, so the unsafe check does not read it", m.name));
        }
    }
    let roots: BTreeSet<&str> = members.iter().flat_map(|m| m.roots.iter().map(String::as_str)).collect();
    let mut sources = Vec::new();
    let mut configs = Vec::new();
    for f in files.iter().filter(|f| !f.submodule) {
        let config = is_cargo_config(&f.path);
        if !config && !f.path.ends_with(".rs") && !roots.contains(f.path.as_str()) {
            continue;
        }
        match read_source(root, f)? {
            Contents::Text(text) if config => configs.push(Source { path: f.path.clone(), text }),
            Contents::Text(text) => sources.push(Source { path: f.path.clone(), text }),
            Contents::Problem(problem) => unread.push(problem),
            Contents::Missing if roots.contains(f.path.as_str()) => {
                unread.push(format!("{}: a target's root file that is not in the working tree, so the unsafe check cannot read it", f.path));
            }
            Contents::Missing => {}
        }
    }
    let mut problems = check(&workspace_manifest, &listed, &members, &sources);
    problems.extend(configs.iter().flat_map(check_cargo_config));
    problems.extend(unread);
    Ok((sources.len(), problems))
}

/// Runs every rule over the workspace.
pub fn run(root: &Path, log: &mut StepLog) -> Result<(), String> {
    log.command("cargo xtask unsafe");
    let (files, problems) = check_workspace(root)?;
    if problems.is_empty() {
        println!("unsafe: {files} Rust files and the crate manifests follow AGENTS.md › `unsafe`");
        Ok(())
    } else {
        Err(format!("unsafe: {} problems:\n  {}", problems.len(), problems.join("\n  ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lines of the uses of `unsafe` code in `source`.
    fn use_lines(source: &str) -> Vec<usize> {
        scan(source).uses.iter().map(|(line, _)| *line).collect()
    }

    #[test]
    fn skips_comments_and_literals_and_counts_their_lines() {
        let source = r###"const A: &str = "a \" unsafe"; unsafe {}
const B: char = '"'; unsafe {}
const C: &str = r#"x " unsafe"#; unsafe {}
// unsafe { in a comment }
/* unsafe /* nested */ unsafe */ unsafe {}
const D: u8 = b'\''; unsafe {}
const E: char = '\u{1F600}'; unsafe {}
const F: [&[u8]; 2] = [b"unsafe", br##"un"safe"##]; const G: &core::ffi::CStr = c"unsafe"; unsafe {}
fn h<'a>(x: &'a str) -> &'a str { 'outer: loop { break 'outer x; } } unsafe {}
const I: char = 'é'; const J: &str = "two
lines with unsafe"; unsafe {}
/// unsafe { in a doc comment }
unsafe {}
"###;
        assert_eq!(use_lines(source), [1, 2, 3, 5, 6, 7, 8, 9, 11, 13]);
    }

    #[test]
    fn raw_identifiers_and_longer_words_are_not_the_keyword() {
        let source = "fn r#unsafe() {}\nfn unsafe_free(is_unsafe: bool) {}\nmod unsafe_code;\nfn f<'r#unsafe>() {}\n";
        assert!(scan(source).uses.is_empty(), "{:?}", scan(source).uses);
        assert_eq!(use_lines("let x = r#unsafe;\nunsafe {}\n"), [2]);
    }

    #[test]
    fn finds_unsafe_code_in_every_form() {
        let source = "unsafe fn a() {}\nunsafe impl Send for B {}\nunsafe trait C {}\nunsafe extern \"C\" {}\n#[unsafe(no_mangle)]\n\
                      #[no_mangle]\n#[export_name = \"e\"]\n#[link_section = \".f\"]\n#[cfg_attr(unix, no_mangle)]\nfn g() {}\n";
        assert_eq!(use_lines(source), [1, 2, 3, 4, 5, 6, 7, 8, 9]);
    }

    #[test]
    fn finds_each_attribute_that_relaxes_unsafe_code() {
        let relaxed = |source: &'static str| scan(source).relaxed.iter().map(|r| (r.line, r.level, r.inner)).collect::<Vec<_>>();
        assert_eq!(relaxed("#[allow(unsafe_code)]\nfn f() {}\n"), [(1, "allow", false)]);
        assert_eq!(relaxed("#![warn(dead_code, unsafe_code)]\n"), [(1, "warn", true)]);
        assert_eq!(relaxed("#[expect(unsafe_code, reason = \"x\")]\nfn f() {}\n"), [(1, "expect", false)]);
        assert_eq!(relaxed("#[cfg_attr(test, allow(\n    unsafe_code\n))]\nfn f() {}\n"), [(2, "allow", false)]);
        assert_eq!(relaxed("#[allow(UNSAFE_CODE)]\nfn f() {}\n"), [(1, "allow", false)]);
        assert_eq!(relaxed("#[cfg_attr(unix, allow(unsafe_code), warn(unsafe_code))]\nfn f() {}\n"), [(1, "allow", false), (1, "warn", false)]);
        let lints = |source: &'static str| scan(source).relaxed.iter().map(|r| (r.line, r.lint)).collect::<Vec<_>>();
        assert_eq!(
            lints(
                "#![allow(clippy::undocumented_unsafe_blocks)]\n#[allow(unsafe_op_in_unsafe_fn)]\n#[cfg_attr(unix, warn(clippy :: restriction))]\n\
                 #[expect(rust_2024_compatibility)]\n#[allow(clippy::UNDOCUMENTED_UNSAFE_BLOCKS, dead_code)]\nfn f() {}\n"
            ),
            [
                (1, "clippy::undocumented_unsafe_blocks"),
                (2, "unsafe_op_in_unsafe_fn"),
                (3, "clippy::restriction"),
                (4, "rust_2024_compatibility"),
                (5, "clippy::undocumented_unsafe_blocks")
            ]
        );
        for source in [
            "#![forbid(unsafe_code)]\n",
            "#[deny(unsafe_code)]\nfn f() {}\n",
            "#[deny(clippy::undocumented_unsafe_blocks, unsafe_op_in_unsafe_fn)]\nfn f() {}\n",
            "#[allow(undocumented_unsafe_blocks, restriction, other::unsafe_op_in_unsafe_fn)]\nfn f() {}\n",
            "mod unsafe_code;\nfn f() { unsafe_code::run(allow(x)); }\n",
            "#[allow(dead_code)]\nmod unsafe_code;\n",
            "#[cfg(unsafe_code)]\nfn f() {}\n",
            "// #[allow(unsafe_code)]\n",
            "const A: &str = \"#[allow(unsafe_code)]\";\n",
        ] {
            assert!(relaxed(source).is_empty(), "{source}");
        }
    }

    #[test]
    fn reads_the_module_declaration_a_relaxing_attribute_is_on() {
        let module = |source: &'static str| scan(source).relaxed.first().and_then(|r| r.module);
        assert_eq!(module("#[allow(unsafe_code)]\nmod ffi;\n"), Some(("ffi", false)));
        assert_eq!(module("/// Docs.\n#[cfg(unix)]\n#[allow(unsafe_code)]\n#[cfg(target_os = \"macos\")]\nmod ffi;\n"), Some(("ffi", false)));
        assert_eq!(module("#[allow(unsafe_code)]\npub(crate) mod ffi;\n"), Some(("ffi", true)));
        assert_eq!(module("#[allow(unsafe_code)]\npub(in crate::platform) mod ffi;\n"), Some(("ffi", true)));
        assert_eq!(module("#[allow(unsafe_code)]\npub mod ffi;\n"), Some(("ffi", true)));
        for source in [
            "#[allow(unsafe_code)]\nmod ffi {}\n",
            "#[allow(unsafe_code)]\nfn ffi() {}\n",
            "#[allow(unsafe_code)]\npub(crate) fn ffi() {}\n",
            "#[allow(unsafe_code)]\npub(other) mod ffi;\n",
            "mod outer {\n    #[allow(unsafe_code)]\n    mod ffi;\n}\n",
            "#![allow(unsafe_code)]\nmod ffi;\n",
        ] {
            assert_eq!(module(source), None, "{source}");
        }
        for source in ["m!(#[allow(unsafe_code)] mod ffi;);", "m![#[allow(unsafe_code)] mod ffi;];"] {
            let s = scan(source);
            assert_eq!(s.relaxed.len(), 1, "{source}");
            assert_eq!(s.relaxed[0].module, None, "{source}");
        }
        let both = scan("#[allow(unsafe_code)]\n#[cfg_attr(unix, allow(unsafe_code))]\nmod ffi;\n");
        assert_eq!(both.relaxed.iter().map(|r| r.module).collect::<Vec<_>>(), [Some(("ffi", false)); 2]);
    }

    #[test]
    fn finds_raw_pointer_types() {
        let s = scan(
            "fn f(p: *const u8, q: *mut Vec<*const u8>) {\n    let r = p as *const ();\n    \
             let x = *q; let y = a * b; let z = &mut x; const C: u8 = 1; let w = *const_value;\n    \
             let v = 2 * const { 3 }; let u = n *const {\n 4\n };\n}\n",
        );
        assert_eq!(s.raw_pointers, [1, 2]);
        let s = scan(
            "let p = &raw const x;\nlet q = &raw mut y;\nlet r = core::ptr::r#addr_of!(x);\nuse std::ptr::addr_of_mut;\n\
             let raw = 1; let a = &raw; let b = raw as u8; let c = &mut raw_value; const D: u8 = 0;\n",
        );
        assert_eq!(s.raw_pointers, [1, 2, 3, 4]);
    }

    #[test]
    fn finds_global_asm() {
        assert_eq!(
            use_lines("core::arch::global_asm!(\"nop\");\nuse core::arch::global_asm as g;\ncore::arch::r#global_asm!(\"nop\");\n"),
            [1, 2, 3]
        );
    }

    #[test]
    fn removes_inline_code_spans() {
        for (line, expected) in [("a `b` c", "a  c"), ("a `'b'` c", "a `'b'` c"), ("`` a ` b ``", ""), ("` `` x ``", "` "), ("```", "```")] {
            assert_eq!(without_inline_spans(line), expected, "{line}");
        }
        let line = (1..2000).map(|n| "`".repeat(n) + "x").collect::<String>();
        assert_eq!(without_inline_spans(&line), line);
    }

    /// Doc comment lines are read as Rust outside inline code spans, including prose and all fences.
    #[test]
    fn finds_unsafe_code_in_doc_tests() {
        let source = "/// Text with unsafe in it.\n///\n/// ```\n/// let x = unsafe { f() };\n/// ```\nfn a() {}\n\
                      //! ```no_run,edition2024\n//! # unsafe fn hidden() {}\n//! ```\n\
                      /// ```text\n/// unsafe {}\n/// ```\n/// ~~~sh\n/// unsafe\n/// ~~~\n\
                      /**\n * ```rust\n * unsafe impl Send for S {}\n * ```\n */\nstruct S;\n\
                      ///\n///     unsafe {}\n///\n/// Not code:\n///     unsafe\n\
                      //// ```\n//// unsafe {}\n//// ```\n/*** ```\nunsafe {}\n``` */\n\
                      /// ````\n/// ```\n/// unsafe {}\n/// ````\nfn b() {}\n/// ```\n/// unsafe {}\n";
        let s = scan(source);
        assert_eq!(s.doc_tests, [4, 8, 11, 18, 23, 35, 39], "{:?}", s.doc_tests);
        assert!(s.uses.is_empty(), "{:?}", s.uses);
        // Fences inside block quotes and list items.
        let nested = "/// > ```rust\n/// > unsafe { f() }\n/// > ```\n///\n/// - ```\n///   unsafe { g() }\n///   ```\n///\n\
                      /// 1. Text\n///\n///    > > ```\n///    > > unsafe {}\n///    > > ```\nfn c() {}\n";
        assert_eq!(scan(nested).doc_tests, [2, 6, 12]);
        // A fence that a block doc comment opens and line doc comments close.
        assert_eq!(scan("/** ```\n*/\n/// unsafe {}\n/// ```\nfn d() {}\n").doc_tests, [3]);
        assert_eq!(scan("/// ```\n#[inline]\n/// unsafe {}\n/// ```\nfn e() {}\n").doc_tests, [3]);
        assert_eq!(scan("/// ```\nfn f() {}\n/// unsafe {}\n/// ```\nfn g() {}\n").doc_tests, [3]);
        assert_eq!(scan("/// ~~~\n/// ~~~text\n/// unsafe {}\n/// ~~~\nfn h() {}\n").doc_tests, [3]);
        assert_eq!(scan("/// ```a`b```\n///\n/// ```\n/// unsafe {}\n/// ```\nfn i() {}\n").doc_tests, [4]);
        assert_eq!(scan("/// > ```text\n///\n/// ```\n/// unsafe {}\n/// ```\nfn j() {}\n").doc_tests, [4]);
        assert_eq!(scan("/// - ```text\n///   x\n/// ```\n/// unsafe {}\n/// ```\nfn k() {}\n").doc_tests, [4]);
        assert_eq!(scan("/// 10. ```text\n///     x\n///     ```\n///\n///     ```\n///     unsafe {}\n///     ```\nfn l() {}\n").doc_tests, [6]);
        for source in [
            "/// This is unsafe because it reads `*p`.\n/// The call is unsafe (see\n/// below).\nfn f() {}\n",
            "/// Calls `unsafe fn read` and `unsafe { x }`.\nfn f() {}\n",
        ] {
            assert_eq!(scan(source).doc_tests, Vec::<usize>::new(), "{source}");
        }
        for (source, expected) in [
            ("/// HTML: <!--\n/// ```text\n/// -->\n/// ```rust\n/// unsafe {}\n/// ```\nfn f() {}\n", vec![5]),
            ("/// ```\n/// let s = \"\n/// \"; unsafe { f() }\n/// ```\nfn f() {}\n", vec![3]),
            // Only a line that starts inside a string with escapes reads this one: a plain lexing opens a comment at
            // `/*`, and a raw string closes at the escaped quote.
            ("/// ```\n/// let s = \"\n/// /*\\\" x \"; unsafe { f() }\n/// ```\nfn f() {}\n", vec![3]),
            ("/// ```\n/// /*\n/// */ unsafe { f() }\n/// ```\nfn f() {}\n", vec![3]),
            ("/// ```\n/// let s = r#\"\n/// \"#; unsafe { f() }\n/// ```\nfn f() {}\n", vec![3]),
            ("/// let a = '`'; unsafe { f() } let b = '`';\nfn f() {}\n", vec![1]),
            ("/// unsafe\n/// // comment\n/// {}\nfn f() {}\n", vec![1]),
            ("/// unsafe\n/// # {}\nfn f() {}\n", vec![1]),
            ("/// > unsafe\n/// > {}\nfn f() {}\n", vec![1]),
            ("/**\n * unsafe\n * {}\n */\nfn f() {}\n", vec![2]),
            ("/// unsafe /*\n/// */ {}\nfn f() {}\n", vec![1]),
            ("/// unsafe /*\n/// comment\n/// */ {}\nfn f() {}\n", vec![1]),
            ("/// unsafe /* a\n/// b */\n///\n/// // c\n/// > # fn x() {}\nfn f() {}\n", vec![1]),
            ("/// unsafe\n/// because\n/// {}\nfn f() {}\n", Vec::<usize>::new()),
            ("/// #[unsafe(naked)]\n/// #[\n///   no_mangle]\n/// core::arch::global_asm!(\"\");\nfn f() {}\n", vec![1, 3, 4]),
            ("/// #[\n/// unsafe(naked)]\n/// extern \"C\" fn f() { core::arch::naked_asm!(\"ret\") }\n", vec![3]),
            ("/// core::arch::r#naked_asm!(\"ret\");\n", vec![1]),
            ("/// \"##; unsafe impl Send for S {}\n/// */ */ unsafe fn f() {}\n", vec![1, 2]),
            ("/// ``unsafe {} ` x`` and `global_asm`.\r\n/// `unsafe {} and unsafe {}\r\n", vec![2]),
            ("/// r#unsafe {}\n/// r#global_asm\n/// r#export_name\n/// r#link_section\n", vec![2, 3, 4]),
        ] {
            assert_eq!(scan(source).doc_tests, expected, "{source}");
        }
        for (count, expected) in [(MAX_DOC_STATES, vec![]), (MAX_DOC_STATES + 1, vec![1])] {
            let source = format!("/// {}x\nfn f() {{}}\n", "*/ ".repeat(count));
            assert_eq!(scan(&source).doc_tests, expected, "{source}");
            let quotes: String = (0..count).map(|hashes| format!("\"{} ", "#".repeat(hashes))).collect();
            let source = format!("/// {quotes}x\nfn f() {{}}\n");
            assert_eq!(scan(&source).doc_tests, expected, "{source}");
        }
        let source = format!("/// unsafe /*\n{}/// */ {{}}\n", "/// x\n".repeat(MAX_FOLLOWER_LINES + 1));
        assert_eq!(scan(&source).doc_tests, [1]);
        let source = format!("/// unsafe /*\n{}", "/// x\n".repeat(MAX_FOLLOWER_LINES));
        assert!(scan(&source).doc_tests.is_empty());
        assert!(scan("/// unsafe\n/// x\n/// x\n").doc_tests.is_empty());
        let text = "unsafe /*";
        let following = vec![(2, "x".repeat(MAX_FOLLOWER_BYTES - text.len() - 1))];
        assert!(!doc_line_uses(text, &following));
        let mut following = following;
        following.push((3, "*/ {}".to_owned()));
        assert!(doc_line_uses(text, &following));
        assert!(doc_line_uses(text, &[(2, "x".repeat(MAX_FOLLOWER_BYTES))]));
    }

    /// Bare visibility is recorded for items, fields and methods, once per line.
    #[test]
    fn finds_bare_pub_lines() {
        let s = scan(
            "pub fn f() {}\npub struct S { pub x: u8 }\npub(crate) fn a() {}\npub(super) fn b() {}\n\
             pub(in crate::a) fn c() {}\npub(self) fn d() {}\n// pub fn ignored() {}\n\
             const TEXT: &str = \"pub\";\n/* pub */\nimpl S { pub fn method() {} }\n",
        );
        assert_eq!(s.public_items, [1, 2, 10]);
        assert_eq!(scan("struct Pair(pub (u8, u8));\n").public_items, [1]);
        assert_eq!(scan("struct Pair(pub (crate::Width, super::Height));\n").public_items, [1]);
    }

    /// Macro definitions and `include!` calls are recorded, with plain or raw names.
    #[test]
    fn finds_macro_rules_and_include() {
        let s = scan(
            "macro_rules! m { () => {} }\nmacro_rules ! n { () => {} }\n// macro_rules! o {}\nconst TEXT: &str = \"macro_rules!\";\n\
             fn macro_rules() {}\nr#macro_rules! p { () => {} }\ninclude!(\"a.in\");\nstd::include!(concat!(env!(\"OUT_DIR\"), \"/b.rs\"));\n\
             let include = include_str!(\"c\");\nfn include() {}\n",
        );
        assert_eq!(s.macro_rules, [1, 2, 6]);
        assert_eq!(s.includes, [7, 8]);
    }

    /// Path attributes are recorded with plain or raw names, including conditional attributes.
    #[test]
    fn finds_path_attributes() {
        let s = scan(
            "#[path = \"a.rs\"]\nmod a;\n#[cfg_attr(unix, path = \"b.rs\")]\nmod b;\n#[doc = \"path\"]\n#[cfg(path = \"c\")]\n\
             #[doc(path = \"d\")]\nfn path() { let path = 1; }\n\
             #[r#path = \"a.rs\"]\nmod a;\n#[r#cfg_attr(unix, r#path = \"b.rs\")]\nmod b;\n",
        );
        assert_eq!(s.paths, [1, 3, 9, 11]);
    }

    #[test]
    fn reads_identifiers_by_their_unicode_properties() {
        // A combining mark (U+0301) continues an identifier, and `℘` (U+2118) starts one, so neither
        // identifier holds the keyword `unsafe`. A raw `r#unsafe` is not the keyword either.
        let source = "fn cafe\u{301}unsafe() {}\nfn \u{2118}unsafe() {}\nfn f() { let r#unsafe = 1; unsafe {} }\n";
        assert_eq!(use_lines(source), [3]);
    }

    const TABLE: &str = "### `unsafe`\n\n| Module | Why |\n|--------|-----|\n\
                         | `shellcraft-platform::macos::secure_input` | secure keyboard entry has no safe wrapper |\n\
                         | `shellcraft-platform::windows::pcp` | key storage |\n\n### Next\n";

    #[test]
    fn reads_the_allowlist_table() {
        let listed = parse_table(TABLE).unwrap();
        assert_eq!(
            listed.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["shellcraft-platform::macos::secure_input", "shellcraft-platform::windows::pcp"]
        );
        assert_eq!(listed[0].name(), "secure_input");
        assert!(parse_table("### `unsafe`\n\n| Module | Why |\n|--------|-----|\n\nText\n").unwrap().is_empty());
        // A table with the same header in another section is not the allowlist.
        let other = "### Hot-path modules\n\n| Module | Why |\n|--------|-----|\n| `shellcraft-engine::grid` | hot |\n\n";
        assert!(parse_table(&format!("{other}### `unsafe`\n\n| Module | Why |\n|--------|-----|\n\n### Next\n")).unwrap().is_empty());
        assert!(
            parse_table(&format!("{other}### `unsafe`\n\nNo table.\n\n### Next\n| Module | Why |\n|--------|-----|\n"))
                .unwrap_err()
                .contains("no `unsafe` table")
        );
        assert!(parse_table(other).unwrap_err().contains("no section headed"));
        for heading in ["###\t`unsafe`", "### `unsafe` ###", "###\t `unsafe`\t##"] {
            assert_eq!(parse_table(&TABLE.replacen("### `unsafe`", heading, 1)).unwrap(), listed, "{heading:?}");
        }
        for heading in ["## `unsafe`", "#### `unsafe`", "###`unsafe`", "### `unsafe`###", "### `unsafe` ## text"] {
            assert!(parse_table(&TABLE.replacen("### `unsafe`", heading, 1)).unwrap_err().contains("no section headed"), "{heading:?}");
        }
        for heading in ["#", "##\tNext", "### ###"] {
            let later_table = format!("### `unsafe`\n\n{heading}\n| Module | Why |\n|--------|-----|\n");
            assert!(parse_table(&later_table).unwrap_err().contains("no `unsafe` table"), "{heading:?}");
        }
        for line in ["#### Next", "##### Next", "###### Next", "####### Next", "###Next"] {
            let table = TABLE.replacen("### `unsafe`\n", &format!("### `unsafe`\n{line}\n"), 1);
            assert_eq!(parse_table(&table).unwrap(), listed, "{line:?}");
        }
        // A heading in a fenced example is not the section.
        let fenced = "```md\n### `unsafe`\n\nNo table.\n```\n\n### `unsafe`\n\n| Module | Why |\n|--------|-----|\n| `shellcraft-a::b` | c |\n";
        assert_eq!(parse_table(fenced).unwrap().len(), 1);
        // A fence closes only on its own character, at least as many times.
        let nested = format!("~~~~`md`\n```\n{TABLE}```\n~~~\n~~~~\n\n### `unsafe`\n\n| Module | Why |\n|--------|-----|\n");
        assert!(parse_table(&nested).unwrap().is_empty());
        let before_separator = TABLE.replace("|--------|-----|", "```md\n```\n|--------|-----|");
        assert!(parse_table(&before_separator).unwrap_err().contains("no separator row"));
        let before_row = TABLE.replace("| `shellcraft-platform::windows::pcp`", "~~~md\n~~~\n| `shellcraft-platform::windows::pcp`");
        assert_eq!(parse_table(&before_row).unwrap(), listed[..1]);
        let inline = format!("```code``` text\n\n{TABLE}");
        assert_eq!(parse_table(&inline).unwrap(), listed);
    }

    #[test]
    fn rejects_a_malformed_allowlist_table() {
        let bad = |from: &str, to: &str| {
            assert!(TABLE.contains(from), "{from}");
            parse_table(&TABLE.replace(from, to)).unwrap_err()
        };
        assert!(bad("| Module | Why |", "| Module | Reason |").contains("no `unsafe` table"));
        assert!(bad("|--------|-----|\n", "").contains("separator"));
        assert!(bad("`shellcraft-platform::windows::pcp`", "shellcraft-platform::windows::pcp").contains("backticks"));
        assert!(bad("::windows::pcp", "").contains("not `<crate>::<module path>`"));
        assert!(bad("::pcp", "::9pcp").contains("not `<crate>::<module path>`"));
        assert!(bad("| key storage |", "|  |").contains("no reason"));
        assert!(bad("windows::pcp", "macos::secure_input").contains("more than one row"));
        assert!(bad("| key storage |", "| key | storage |").contains("two cells"));
    }

    const WORKSPACE: &str = "[workspace.lints.rust]\nunsafe_code = \"forbid\"\n\n[workspace.lints.clippy]\nunwrap_used = \"deny\"\n\
                             all = { level = \"warn\", priority = -1 }\n";

    /// The lints of a crate that holds a listed module, for [`WORKSPACE`].
    const OWN_LINTS: &str = "[lints.rust]\nunsafe_code = \"deny\"\nunsafe_op_in_unsafe_fn = \"deny\"\n\n[lints.clippy]\nunwrap_used = \"deny\"\n\
                             all = { level = \"warn\", priority = -1 }\nundocumented_unsafe_blocks = \"deny\"\n";

    const WORKSPACE_LINTS: &str = "[lints]\nworkspace = true\n";

    #[test]
    fn a_shebang_does_not_start_rust_tokens_or_shift_their_lines() {
        for source in ["#!/usr/bin/env -S rustx pub\npub fn entry() {}", "\u{feff}#!/usr/bin/env -S rustx pub\r\npub fn entry() {}"] {
            assert_eq!(scan(source).public_items, [2], "{source:?}");
        }

        assert!(scan("#!/usr/bin/env -S rustx pub").public_items.is_empty());
        assert_eq!(scan("#! /* ordinary */ [allow(dead_code)]\npub fn entry() {}").public_items, [2]);
        assert_eq!(scan("#! /*! documentation */ pub\npub fn entry() {}").public_items, [2]);
        let attribute = "#! /* ordinary */ [cfg_attr(any(), path = \"alternate.rs\")]\npub fn entry() {}";
        assert_eq!(scan(attribute).paths, [1]);
    }

    #[test]
    fn duplicate_normalized_lint_names_are_reported_in_both_manifests() {
        let setting = "dead_code = \"warn\"\ndead-code = \"warn\"\n";
        let workspace = WORKSPACE.replace("[workspace.lints.rust]\n", &format!("[workspace.lints.rust]\n{setting}"));
        let problems = check(&workspace, &[], &[], &[]);
        assert!(problems.iter().any(|problem| problem.contains("Cargo.toml") && problem.contains("duplicate") && problem.contains("dead_code")));

        let listed = [parse_module("shellcraft-platform::macos::secure_input").unwrap()];
        let lints = OWN_LINTS.replace("[lints.rust]\n", &format!("[lints.rust]\n{setting}"));
        let problems = check(WORKSPACE, &listed, &[member("shellcraft-platform", &lints)], &[]);
        assert!(
            problems.iter().any(|problem| problem.contains("shellcraft-platform") && problem.contains("duplicate") && problem.contains("dead_code"))
        );
    }

    #[test]
    fn a_target_root_has_its_own_source_policy_inside_a_listed_modules_folder() {
        let listed = [parse_module("shellcraft-platform::macos::secure_input").unwrap()];
        let path = "crates/shellcraft-platform/src/macos/secure_input/standalone.rs";
        let mut members = [member("shellcraft-platform", OWN_LINTS)];
        let sources = [source(path, "pub fn entry() {}")];
        let restricted_public_item = |problem: &String| problem.starts_with(path) && problem.contains("a plain `pub`");
        assert!(check(WORKSPACE, &listed, &members, &sources).iter().any(restricted_public_item));

        members[0].roots.push(path.to_owned());
        assert!(!check(WORKSPACE, &listed, &members, &sources).iter().any(restricted_public_item));
    }

    fn member(name: &str, lints: &str) -> Member {
        Member {
            name: name.into(),
            manifest: format!("[package]\nname = \"{name}\"\n\n{lints}"),
            manifest_path: format!("/w/crates/{name}/Cargo.toml"),
            dir: Some(format!("crates/{name}")),
            lib: Some(format!("crates/{name}/src/lib.rs")),
            roots: vec![format!("crates/{name}/src/lib.rs")],
        }
    }

    fn source(path: &str, text: &str) -> Source {
        Source { path: path.into(), text: text.into() }
    }

    const LIB: &str = "crates/shellcraft-platform/src/lib.rs";
    const MACOS: &str = "crates/shellcraft-platform/src/macos.rs";
    const SECURE_INPUT: &str = "crates/shellcraft-platform/src/macos/secure_input.rs";

    /// `shellcraft-platform`, which holds the listed module `macos::secure_input` and follows every
    /// rule, and `shellcraft-engine`, which uses the workspace lints.
    fn platform() -> (Vec<Listed>, Vec<Member>, Vec<Source>) {
        let listed = vec![parse_module("shellcraft-platform::macos::secure_input").unwrap()];
        let members = vec![member("shellcraft-platform", OWN_LINTS), member("shellcraft-engine", WORKSPACE_LINTS)];
        let sources = vec![
            source(LIB, "pub mod macos;\n"),
            source(
                MACOS,
                "#[cfg(target_os = \"macos\")]\n#[allow(unsafe_code)]\nmod secure_input;\n\n/// Turns secure input on.\n\
                 pub fn enable() -> bool {\n    secure_input::enable()\n}\n",
            ),
            source(
                SECURE_INPUT,
                "pub(super) fn enable() -> bool {\n    // SAFETY: the call takes no arguments.\n    unsafe { EnableSecureEventInput() == 0 }\n}\n\n\
                 unsafe extern \"C\" {\n    fn EnableSecureEventInput() -> i32;\n}\n",
            ),
            source("crates/shellcraft-engine/src/lib.rs", "pub fn run() {}\n"),
        ];
        (listed, members, sources)
    }

    #[test]
    fn a_listed_module_with_its_declaration_and_lints_passes() {
        let (listed, members, mut sources) = platform();
        assert_eq!(check(WORKSPACE, &listed, &members, &sources), Vec::<String>::new());
        // A parent module declared behind `cfg` counts, whatever the host.
        sources[0].text = "/// macOS only.\n#[cfg(target_os = \"macos\")]\npub(crate) mod macos;\n".into();
        assert_eq!(check(WORKSPACE, &listed, &members, &sources), Vec::<String>::new());
    }

    #[test]
    fn each_rule_for_a_listed_module_is_checked() {
        // The file to change (`Cargo.toml` is the crate's manifest), the text to replace, the new
        // text, and the problem it gives.
        let cases: &[(&str, &str, &str, &str)] = &[
            ("Cargo.toml", OWN_LINTS, WORKSPACE_LINTS, "instead of `[lints] workspace = true`"),
            ("Cargo.toml", "unsafe_code = \"deny\"", "unsafe_code = \"allow\"", "does not set `unsafe_code = \"deny\"`"),
            ("Cargo.toml", "unsafe_op_in_unsafe_fn = \"deny\"\n", "", "does not set `unsafe_op_in_unsafe_fn = \"deny\"`"),
            ("Cargo.toml", "undocumented_unsafe_blocks = \"deny\"\n", "", "does not set `undocumented_unsafe_blocks = \"deny\"`"),
            ("Cargo.toml", "unwrap_used = \"deny\"\n", "", "does not copy the workspace's `unwrap_used = \"deny\"`"),
            (
                "Cargo.toml",
                "undocumented_unsafe_blocks = \"deny\"\n",
                "undocumented_unsafe_blocks = \"deny\"\nrestriction = { level = \"allow\", priority = 1 }\n",
                "sets `restriction` to `allow`, which relaxes `clippy::restriction`",
            ),
            (
                "Cargo.toml",
                "unsafe_op_in_unsafe_fn = \"deny\"\n",
                "unsafe_op_in_unsafe_fn = \"deny\"\nrust-2024-compatibility = \"warn\"\n",
                "sets `rust_2024_compatibility` to `warn`",
            ),
            ("Cargo.toml", "priority = -1", "priority = 0", "does not copy the workspace's `all = { level = \"warn\", priority = -1 }`"),
            (MACOS, "mod secure_input;", "pub mod secure_input;", "`shellcraft-platform::macos::secure_input` is declared with `pub`"),
            (MACOS, "mod secure_input;", "pub(crate) mod secure_input;", "`shellcraft-platform::macos::secure_input` is declared with `pub`"),
            (MACOS, "#[allow(unsafe_code)]\n", "", "no `#[allow(unsafe_code)] mod secure_input;` declares it in"),
            (MACOS, "#[allow(unsafe_code)]", "#[cfg_attr(unix, allow(unsafe_code))]", "no `#[allow(unsafe_code)] mod secure_input;` declares it in"),
            (MACOS, "#[allow(unsafe_code)]", "#[warn(unsafe_code)]", "`warn(unsafe_code)` on the declaration"),
            (MACOS, "#[allow(unsafe_code)]", "#[allow(unsafe_code)]\n#[cfg_attr(unix, warn(unsafe_code))]", "`warn(unsafe_code)` on the declaration"),
            (MACOS, "pub fn enable", "pub fn raw(p: *const u8) {}\npub fn enable", "macos.rs:6: a raw pointer outside"),
            (MACOS, "pub fn enable", "pub fn raw(x: &u8) { let _p = &raw const *x; }\npub fn enable", "macos.rs:6: a raw pointer outside"),
            (MACOS, "pub fn enable", "include!(\"gen.in\");\npub fn enable", "macos.rs:6: `include!` outside the modules"),
            (SECURE_INPUT, "pub(super) fn", "pub fn", "secure_input.rs:1: a plain `pub` in `shellcraft-platform::macos::secure_input`"),
            (
                SECURE_INPUT,
                "pub(super) fn",
                "macro_rules! m { ($l:ident) => { #[$l(unsafe_code)] fn g() {} } }\npub(super) fn",
                "secure_input.rs:1: `macro_rules!` in `shellcraft-platform::macos::secure_input`",
            ),
            (
                SECURE_INPUT,
                "pub(super) fn",
                "#![allow(clippy::undocumented_unsafe_blocks)]\npub(super) fn",
                "secure_input.rs:1: `allow(clippy::undocumented_unsafe_blocks)` relaxes a lint",
            ),
            (
                "crates/shellcraft-engine/src/lib.rs",
                "pub fn run() {}",
                "/// ```\n/// unsafe { core::hint::unreachable_unchecked() }\n/// ```\npub fn run() {}",
                "engine/src/lib.rs:2: `unsafe` code in a doc test",
            ),
            (
                "crates/shellcraft-engine/src/lib.rs",
                "pub fn run() {}",
                "#[allow(unsafe_op_in_unsafe_fn)]\npub fn run() {}",
                "engine/src/lib.rs:1: `allow(unsafe_op_in_unsafe_fn)` relaxes a lint",
            ),
            ("crates/shellcraft-engine/src/lib.rs", "pub fn run() {}", "core::arch::global_asm!(\"\");", "engine/src/lib.rs:1: `global_asm` outside"),
            (
                MACOS,
                "#[allow(unsafe_code)]\nmod",
                "#[allow(unsafe_code)]\n#[path = \"macos/secure_input.rs\"]\nmod",
                "macos.rs:3: a `path` attribute in a crate that holds",
            ),
            (LIB, "pub mod macos;\n", "pub mod macos;\npub fn f() { unsafe {} }\n", "lib.rs:2: `unsafe` outside the modules"),
            (LIB, "pub mod macos;\n", "", "but no `mod macos;` in crates/shellcraft-platform/src/lib.rs declares its parent module"),
            (
                LIB,
                "pub mod macos;\n",
                "pub mod macos {}\n",
                "but no `mod macos;` in crates/shellcraft-platform/src/lib.rs declares its parent module",
            ),
            (
                LIB,
                "pub mod macos;\n",
                "fn f() {\n    mod macos;\n}\n",
                "but no `mod macos;` in crates/shellcraft-platform/src/lib.rs declares its parent module",
            ),
            (
                LIB,
                "pub mod macos;\n",
                "skip!(mod macos;);\nskip![mod macos;];\n",
                "but no `mod macos;` in crates/shellcraft-platform/src/lib.rs declares its parent module",
            ),
            (
                SECURE_INPUT,
                "pub(super) fn",
                "#![allow(unsafe_code)]\npub(super) fn",
                "secure_input.rs:1: `allow(unsafe_code)` outside the declaration",
            ),
            (
                "crates/shellcraft-engine/src/lib.rs",
                "pub fn run() {}",
                "#[cfg(windows)]\npub fn run() { unsafe {} }",
                "engine/src/lib.rs:2: `unsafe` outside",
            ),
        ];
        for &(file, from, to, expect) in cases {
            let (listed, mut members, mut sources) = platform();
            let text = if file == "Cargo.toml" { &mut members[0].manifest } else { &mut sources.iter_mut().find(|s| s.path == file).unwrap().text };
            assert!(text.contains(from), "{from}");
            *text = text.replace(from, to);
            let problems = check(WORKSPACE, &listed, &members, &sources);
            assert_eq!(problems.len(), 1, "{to}: {problems:#?}");
            assert!(problems[0].contains(expect), "{to}: {problems:#?}");
        }
        // Without its file the module is reported; its declaration is still the listed one.
        let (listed, members, mut sources) = platform();
        sources.retain(|s| s.path != SECURE_INPUT);
        let problems = check(WORKSPACE, &listed, &members, &sources);
        assert_eq!(problems.len(), 1, "{problems:#?}");
        assert!(problems[0].contains("neither crates/shellcraft-platform/src/macos/secure_input.rs nor"), "{problems:#?}");
        // Raw pointers, `include!` and `path` attributes outside a crate that holds a listed module
        // are not this check's. Public functions and macros outside the listed module, and raw
        // pointers and `include!` inside it, remain allowed.
        let (listed, members, mut sources) = platform();
        sources[3].text.push_str("pub fn raw(p: *const u8) {}\n#[path = \"x.rs\"]\nmod x;\ninclude!(\"y.in\");\n");
        sources[1].text.push_str("pub fn outside() {}\nmacro_rules! m { () => {} }\n");
        sources[2].text.push_str("fn p(x: &u8) -> *const u8 { &raw const *x }\ninclude!(\"z.in\");\n");
        assert_eq!(check(WORKSPACE, &listed, &members, &sources), Vec::<String>::new());
    }

    #[test]
    fn the_workspace_forbids_unsafe_code() {
        let engine = [member("shellcraft-engine", WORKSPACE_LINTS)];
        for workspace in
            [WORKSPACE.replace("\"forbid\"", "\"deny\""), WORKSPACE.replace("unsafe_code = \"forbid\"\n", ""), "[workspace]\n".to_owned()]
        {
            let problems = check(&workspace, &[], &engine, &[]);
            assert_eq!(problems.len(), 1, "{workspace}: {problems:#?}");
            assert!(problems[0].contains("does not set `unsafe_code = \"forbid\"`"), "{problems:#?}");
        }
        let table = WORKSPACE.replace("unsafe_code = \"forbid\"", "unsafe-code = { level = \"forbid\", priority = 1 }");
        assert_eq!(check(&table, &[], &engine, &[]), Vec::<String>::new());
    }

    #[test]
    fn a_crate_without_a_listed_module_uses_the_workspace_lints() {
        for lints in ["", "[lints.rust]\nunsafe_code = \"forbid\"\n", "[lints]\nworkspace = false\n"] {
            let problems = check(WORKSPACE, &[], &[member("shellcraft-engine", lints)], &[]);
            assert_eq!(problems.len(), 1, "{lints}: {problems:#?}");
            assert!(problems[0].contains("`shellcraft-engine` does not use the workspace lints"), "{problems:#?}");
        }
    }

    #[test]
    fn only_a_shellcraft_library_holds_a_listed_module() {
        let mut cli = member("shellcraft-cli", WORKSPACE_LINTS);
        cli.lib = None;
        let members = [member("craft-term", WORKSPACE_LINTS), cli];
        for (module, expect) in [
            ("craft-term::ffi", "only a `shellcraft` crate may hold `unsafe` code"),
            ("shellcraftish::ffi", "only a `shellcraft` crate may hold `unsafe` code"),
            ("shellcraft-missing::ffi", "no workspace member is called `shellcraft-missing`"),
            ("shellcraft-cli::ffi", "`shellcraft-cli` has no library target"),
        ] {
            let problems = check(WORKSPACE, &[parse_module(module).unwrap()], &members, &[]);
            assert_eq!(problems.len(), 1, "{module}: {problems:#?}");
            assert!(problems[0].contains(expect), "{problems:#?}");
        }
    }

    #[test]
    fn only_the_listed_crate_s_module_files_may_hold_unsafe_code() {
        let (listed, mut members, mut sources) = platform();
        let mut nested = member("shellcraft-probe", WORKSPACE_LINTS);
        nested.dir = Some("crates/shellcraft-platform/src/macos/secure_input/probe".into());
        members.push(nested);
        let unsafe_fn = "pub(crate) unsafe fn f() {}\n";
        // A submodule of the listed module, a member inside its folder, a file outside every member,
        // and a file whose name starts with the module's name.
        sources.push(source("crates/shellcraft-platform/src/macos/secure_input/keys.rs", unsafe_fn));
        sources.push(source("crates/shellcraft-platform/src/macos/secure_input/probe/src/lib.rs", unsafe_fn));
        sources.push(source("scripts/gen.rs", unsafe_fn));
        sources.push(source("crates/shellcraft-platform/src/macos/secure_inputs.rs", unsafe_fn));
        let problems = check(WORKSPACE, &listed, &members, &sources);
        for file in ["probe/src/lib.rs:1:", "scripts/gen.rs:1:", "secure_inputs.rs:1:"] {
            assert_eq!(problems.iter().filter(|p| p.contains(file)).count(), 1, "{file} in {problems:#?}");
        }
        assert_eq!(problems.len(), 3, "{problems:#?}");
    }

    #[test]
    fn reads_the_members_and_their_library_from_cargo_metadata() {
        let metadata = br#"{"workspace_root":"/w","packages":[
            {"name":"shellcraft-platform","manifest_path":"/w/crates/platform/Cargo.toml","targets":[
                {"kind":["rlib","cdylib"],"src_path":"/w/crates/platform/src/platform.rs"},
                {"kind":["custom-build"],"src_path":"/w/crates/platform/build.rs"}]},
            {"name":"shellcraft-cli","manifest_path":"/w/apps/shellcraft-cli/Cargo.toml","targets":[
                {"kind":["bin"],"src_path":"/w/apps/shellcraft-cli/src/main.rs"}]},
            {"name":"outside","manifest_path":"/elsewhere/Cargo.toml","targets":[
                {"kind":["proc-macro"],"src_path":"/elsewhere/lib.rs"}]}]}"#;
        let members = members(metadata).unwrap();
        let summary: Vec<(&str, Option<&str>, Option<&str>, Vec<&str>)> =
            members.iter().map(|m| (m.name.as_str(), m.dir.as_deref(), m.lib.as_deref(), m.roots.iter().map(String::as_str).collect())).collect();
        assert_eq!(
            summary,
            [
                (
                    "shellcraft-platform",
                    Some("crates/platform"),
                    Some("crates/platform/src/platform.rs"),
                    vec!["crates/platform/src/platform.rs", "crates/platform/build.rs"]
                ),
                ("shellcraft-cli", Some("apps/shellcraft-cli"), None, vec!["apps/shellcraft-cli/src/main.rs"]),
                ("outside", None, Some("/elsewhere/lib.rs"), vec!["/elsewhere/lib.rs"]),
            ]
        );
        // A listed module of a library at a path of its own is in that file's folder.
        let listed = [parse_module("shellcraft-platform::ffi").unwrap()];
        let mut problems = Vec::new();
        let found = modules(&listed, &members, &mut problems);
        assert_eq!(
            found.iter().map(|m| (m.base.as_str(), m.parents.clone())).collect::<Vec<_>>(),
            [("crates/platform/src/ffi", vec!["crates/platform/src/platform.rs".to_owned()])]
        );
        assert!(problems.is_empty(), "{problems:#?}");
    }

    #[test]
    fn rejects_flags_that_lower_lint_levels_in_cargo_config() {
        let config = |text: &str| check_cargo_config(&source(".cargo/config.toml", text));
        let problems = config(
            "[alias]\nxtask = \"run -A x\"\n\n[build]\nrustflags = [\"--cap-lints\", \"allow\"]\nrustdocflags = \"-C opt-level=1 -Aunsafe_code\"\n\n\
             [target.'cfg(unix)']\nrustflags = [\"-W\", \"unsafe-code\", \"--force-warn=unsafe_code\"]\n\n[host]\nrustflags = [\"--allow\", \"unsafe_code\"]\n",
        );
        let expected = [
            "`--cap-lints` in `build.rustflags`",
            "`-Aunsafe_code` in `build.rustdocflags`",
            "`-W` in `target.cfg(unix).rustflags`",
            "`--force-warn=unsafe_code` in `target.cfg(unix).rustflags`",
            "`--allow` in `host.rustflags`",
        ];
        assert_eq!(problems.len(), expected.len(), "{problems:#?}");
        for e in expected {
            assert_eq!(problems.iter().filter(|p| p.contains(e)).count(), 1, "{e} in {problems:#?}");
        }
        assert!(config("[build]\nrustflags = [\"-D\", \"warnings\", \"-C\", \"target-cpu=native\"]\n").is_empty());
        assert!(config("[build\n")[0].contains("not valid TOML"));
        assert!(is_cargo_config(".cargo/config.toml") && is_cargo_config("crates/x/.cargo/config") && !is_cargo_config("x.cargo/config.toml"));
    }

    /// Removes a folder when it goes out of scope, a failed assertion included.
    struct TempDir(std::path::PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            // A folder that is already gone needs no removal.
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn checks_whether_an_index_symlink_is_present() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let dir = TempDir(std::env::temp_dir().join(format!("xtask-unsafe-link-{}-{nanos}", std::process::id())));
        std::fs::create_dir(&dir.0).unwrap();
        let mut file = layers::GitFile { path: "linked.rs".into(), link: true, tracked: true, sparse: false, submodule: false };
        let path = dir.0.join(&file.path);
        std::fs::write(&path, "target.rs").unwrap();
        assert!(matches!(read_source(&dir.0, &file).unwrap(), Contents::Problem(problem) if problem.contains("a symbolic link")));
        std::fs::remove_file(path).unwrap();
        assert!(matches!(read_source(&dir.0, &file).unwrap(), Contents::Missing));
        file.sparse = true;
        assert!(matches!(read_source(&dir.0, &file), Err(problem) if problem.contains("sparse checkout")));
    }

    /// Runs the whole check on a small Git repository with a workspace that Cargo reads: a crate that
    /// holds the listed module `shellcraft-platform::macos::secure_input` and follows every rule, a
    /// crate with `unsafe` behind `cfg(windows)` and in a file that Git ignores, a crate whose source
    /// folder Git ignores, a crate whose tracked root file is deleted from the working tree, a deleted
    /// tracked file that no target names, and a Cargo configuration that lowers lint levels.
    #[test]
    fn checks_a_real_workspace() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let dir = TempDir(std::env::temp_dir().join(format!("xtask-unsafe-ws-{}-{nanos}", std::process::id())));
        let root = dir.0.clone();
        std::fs::create_dir(&root).unwrap();
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let inherited = "version.workspace = true\nedition.workspace = true\n";
        write(
            "Cargo.toml",
            "[workspace]\nresolver = \"3\"\nmembers = [\"crates/platform\", \"crates/other\", \"crates/hidden\", \"crates/gone\"]\n\n\
             [workspace.package]\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [workspace.lints.rust]\nunsafe_code = \"forbid\"\n\n[workspace.lints.clippy]\nunwrap_used = \"deny\"\n",
        );
        write(
            "AGENTS.md",
            "### `unsafe`\n\n| Module | Why |\n|--------|-----|\n| `shellcraft-platform::macos::secure_input` | secure keyboard entry |\n",
        );
        write(".gitignore", "ignored.rs\ncrates/hidden/src/\n");
        write(
            "crates/platform/Cargo.toml",
            &format!(
                "[package]\nname = \"shellcraft-platform\"\n{inherited}\n[lints.rust]\nunsafe_code = \"deny\"\nunsafe_op_in_unsafe_fn = \"deny\"\n\n\
                 [lints.clippy]\nunwrap_used = \"deny\"\nundocumented_unsafe_blocks = \"deny\"\n"
            ),
        );
        write("crates/platform/src/lib.rs", "pub mod macos;\n");
        write(
            "crates/platform/src/macos.rs",
            "#[allow(unsafe_code)]\nmod secure_input;\n\npub fn enable() -> bool {\n    secure_input::enable()\n}\n",
        );
        write(
            "crates/platform/src/macos/secure_input.rs",
            "pub(super) fn enable() -> bool {\n    // SAFETY: `call` has no preconditions.\n    unsafe { call() }\n}\n\nunsafe fn call() -> bool {\n    true\n}\n",
        );
        let plain = |name: &str| format!("[package]\nname = \"{name}\"\n{inherited}\n[lints]\nworkspace = true\n");
        write("crates/other/Cargo.toml", &plain("shellcraft-other"));
        write("crates/other/src/lib.rs", "#[cfg(windows)]\npub fn f() {\n    unsafe { g() }\n}\n");
        write("crates/other/src/ignored.rs", "fn f() { unsafe {} }\n");
        write("crates/hidden/Cargo.toml", &plain("shellcraft-hidden"));
        write("crates/hidden/src/lib.rs", "");
        write("crates/gone/Cargo.toml", &format!("{}\n[lib]\npath = \"src/root.rs\"\n", plain("shellcraft-gone")));
        write("crates/gone/src/root.rs", "");
        write("crates/other/src/old.rs", "");
        write(".cargo/config.toml", "[build]\nrustflags = [\"--cap-lints\", \"allow\"]\n");
        let git = |args: &[&str]| {
            let mut c = std::process::Command::new("git");
            c.env_remove("GIT_DIR").env_remove("GIT_WORK_TREE").env_remove("GIT_INDEX_FILE").env_remove("GIT_CONFIG");
            let out = c.args(args).current_dir(&root).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git(&["init", "--quiet", "--template="]);
        // Only the ignore rules the fixture writes, not the caller's global ones.
        write("no-excludes", "");
        git(&["config", "--local", "core.excludesFile", &root.join("no-excludes").to_string_lossy()]);
        // Tracked files deleted from the working tree: a target's root file and a file no target names.
        git(&["add", "crates/gone/src/root.rs", "crates/other/src/old.rs"]);
        std::fs::remove_file(root.join("crates/gone/src/root.rs")).unwrap();
        std::fs::remove_file(root.join("crates/other/src/old.rs")).unwrap();
        // A symbolic link to a file outside the crate is reported, not followed.
        #[cfg(unix)]
        std::os::unix::fs::symlink("../../../no-excludes", root.join("crates/other/src/linked.rs")).unwrap();
        let (files, problems) = check_workspace(&root).unwrap();
        drop(dir);
        assert_eq!(files, 4, "{problems:#?}");
        let links = problems.iter().filter(|p| p.starts_with("crates/other/src/linked.rs: a symbolic link")).count();
        assert_eq!(links, usize::from(cfg!(unix)), "{problems:#?}");
        assert_eq!(problems.iter().filter(|p| p.starts_with(".cargo/config.toml: `--cap-lints` in `build.rustflags`")).count(), 1, "{problems:#?}");
        assert_eq!(problems.iter().filter(|p| p.starts_with("crates/other/src/lib.rs:3: `unsafe` outside")).count(), 1, "{problems:#?}");
        assert_eq!(
            problems.iter().filter(|p| p.contains("`shellcraft-hidden`: crates/hidden/src/lib.rs is not among the files")).count(),
            1,
            "{problems:#?}"
        );
        assert_eq!(problems.iter().filter(|p| p.starts_with("crates/gone/src/root.rs: a target's root file")).count(), 1, "{problems:#?}");
        assert_eq!(problems.len(), 4 + links, "{problems:#?}");
    }
}
