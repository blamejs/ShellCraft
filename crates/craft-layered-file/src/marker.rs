//! Section markers in a file's own comment syntax.

use std::fmt::{self, Write};

use crate::device::DeviceId;

/// The marker version this crate writes and reads.
pub const MARKER_VERSION: u32 = 1;

/// The most bytes a marker tag holds.
pub const MAX_TAG_BYTES: usize = 32;

/// The byte order mark an editor may put at the start of a file.
pub(crate) const BOM: char = '\u{feff}';

/// The comment syntax of a file, which its markers use so that the programs reading the file skip
/// them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CommentSyntax {
    /// HTML comments, as in Markdown: `<!-- tag:v1 machine <id> begin -->`.
    Html,
    /// Lines that start with `#`, as in ignore files: `# tag:v1 machine <id> begin`.
    Hash,
}

/// The markers of one kind of file: the program's tag and the file's comment syntax.
///
/// A begin marker is `<tag>:v1 machine <device id> begin` and an end marker is the same with
/// `end`, inside the comment syntax. A line is *marker-shaped* when it opens a comment (`<!--`
/// after optional white space, or one or more `#` with no white space in front) followed by
/// optional white space, the tag in any letter case, optional white space and a `:`. Every
/// marker-shaped line counts as a marker: one that does not read as a begin or end marker of
/// version 1 is reported as [`MarkerLine::UnknownVersion`] or [`MarkerLine::Unreadable`], never
/// as ordinary text. An indented `#` line is a pattern in an ignore file, so it is ordinary text
/// in [`CommentSyntax::Hash`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Markers {
    tag: String,
    syntax: CommentSyntax,
}

/// Why [`Markers::new`] refused a tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TagError {
    /// The tag is empty.
    Empty,
    /// The tag is longer than [`MAX_TAG_BYTES`].
    TooLong,
    /// The tag holds a character other than a lowercase ASCII letter, a digit or `-`, or does
    /// not start with a letter.
    Character(char),
}

/// What a marker-shaped line is, from [`Markers::classify`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MarkerLine {
    /// The start of the device's section.
    Begin(DeviceId),
    /// The end of the device's section.
    End(DeviceId),
    /// A marker of a version other than [`MARKER_VERSION`].
    UnknownVersion,
    /// A line in the marker shape that is not a begin or end marker.
    Unreadable,
}

/// The shape of a marker before its device ID needs to be owned.
pub(crate) enum MarkerCandidate<'a> {
    Begin(&'a str),
    End(&'a str),
    UnknownVersion,
    Unreadable,
}

/// A marker-shaped line found in text that must not hold one, from [`Markers::check_text`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkerInText {
    /// The line's number, counted from 1.
    pub line: usize,
    /// The line, without its line break.
    pub text: String,
}

impl Markers {
    /// Markers with `tag` (1 to 32 lowercase ASCII letters, digits and `-`, starting with a
    /// letter) in `syntax`.
    pub fn new(tag: &str, syntax: CommentSyntax) -> Result<Self, TagError> {
        if tag.is_empty() {
            return Err(TagError::Empty);
        }
        if tag.len() > MAX_TAG_BYTES {
            return Err(TagError::TooLong);
        }
        for (i, c) in tag.chars().enumerate() {
            let allowed = c.is_ascii_lowercase() || (i > 0 && (c.is_ascii_digit() || c == '-'));
            if !allowed {
                return Err(TagError::Character(c));
            }
        }
        Ok(Self { tag: tag.to_owned(), syntax })
    }

    /// The tag.
    pub fn tag(&self) -> &str {
        &self.tag
    }

    /// The comment syntax.
    pub fn syntax(&self) -> CommentSyntax {
        self.syntax
    }

    /// The begin marker line of `device`'s section, without a line break.
    pub fn begin(&self, device: &DeviceId) -> String {
        self.render(device, "begin")
    }

    /// The end marker line of `device`'s section, without a line break.
    pub fn end(&self, device: &DeviceId) -> String {
        self.render(device, "end")
    }

    fn render(&self, device: &DeviceId, which: &str) -> String {
        let mut line = String::with_capacity(self.line_len(device, which));
        self.write_line(&mut line, device, which);
        line
    }

    pub(crate) fn line_len(&self, device: &DeviceId, which: &str) -> usize {
        let (start, end) = self.delimiters();
        let version_digits = MARKER_VERSION.checked_ilog10().unwrap_or(0) as usize + 1;
        start.len() + self.tag.len() + ":v".len() + version_digits + " machine ".len() + device.as_str().len() + " ".len() + which.len() + end.len()
    }

    pub(crate) fn write_line(&self, output: &mut String, device: &DeviceId, which: &str) {
        let (start, end) = self.delimiters();
        let tag = &self.tag;
        let _ = write!(output, "{start}{tag}:v{MARKER_VERSION} machine {device} {which}{end}");
    }

    fn delimiters(&self) -> (&'static str, &'static str) {
        match self.syntax {
            CommentSyntax::Html => ("<!-- ", " -->"),
            CommentSyntax::Hash => ("# ", ""),
        }
    }

    /// What `line` is when it is marker-shaped, or `None` for an ordinary line. A trailing line
    /// break and leading byte order marks (U+FEFF) are ignored.
    pub fn classify(&self, line: &str) -> Option<MarkerLine> {
        Some(match self.candidate(line)? {
            MarkerCandidate::Begin(id) => DeviceId::parse(id).map(MarkerLine::Begin).unwrap_or(MarkerLine::Unreadable),
            MarkerCandidate::End(id) => DeviceId::parse(id).map(MarkerLine::End).unwrap_or(MarkerLine::Unreadable),
            MarkerCandidate::UnknownVersion => MarkerLine::UnknownVersion,
            MarkerCandidate::Unreadable => MarkerLine::Unreadable,
        })
    }

    pub(crate) fn candidate<'a>(&self, line: &'a str) -> Option<MarkerCandidate<'a>> {
        let line = line.trim_start_matches(BOM);
        let start = match self.syntax {
            CommentSyntax::Html => line.trim_start(),
            CommentSyntax::Hash => line,
        };
        let after_colon = self.after_tag(start)?;
        let rest = after_colon.trim_start();
        let Some(version) = rest.strip_prefix('v').or_else(|| rest.strip_prefix('V')) else {
            return Some(MarkerCandidate::Unreadable);
        };
        let digits = version.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return Some(MarkerCandidate::Unreadable);
        }
        let known = version.get(..digits).and_then(|d| d.parse::<u32>().ok()) == Some(MARKER_VERSION);
        if !known {
            return Some(MarkerCandidate::UnknownVersion);
        }
        Some(self.read_exact(start.trim_end(), digits).unwrap_or(MarkerCandidate::Unreadable))
    }

    /// The first marker-shaped line that is ordinary text because hash comments must be unindented.
    pub(crate) fn first_indented_marker<'a>(&self, text: &'a str) -> Option<(usize, &'a str)> {
        if self.syntax != CommentSyntax::Hash {
            return None;
        }
        lines(text).find(|(_, line)| {
            let line = line.trim_start_matches(BOM);
            let unindented = line.trim_start();
            // Removing whitespace can expose a second BOM before the comment opener.
            unindented.len() != line.len() && self.after_tag(unindented.trim_start_matches(BOM)).is_some()
        })
    }

    /// The text after `<opener> <tag> :` when `trimmed` is marker-shaped.
    fn after_tag<'a>(&self, trimmed: &'a str) -> Option<&'a str> {
        let rest = match self.syntax {
            CommentSyntax::Html => trimmed.strip_prefix("<!--")?,
            CommentSyntax::Hash => trimmed.strip_prefix('#')?.trim_start_matches('#'),
        };
        let rest = rest.trim_start();
        let head = rest.get(..self.tag.len())?;
        if !head.eq_ignore_ascii_case(&self.tag) {
            return None;
        }
        rest.get(self.tag.len()..)?.trim_start().strip_prefix(':')
    }

    /// The begin or end marker that `trimmed` is, written exactly as [`Markers::begin`] and
    /// [`Markers::end`] write it.
    fn read_exact<'a>(&self, trimmed: &'a str, digits: usize) -> Option<MarkerCandidate<'a>> {
        let body = match self.syntax {
            CommentSyntax::Html => trimmed.strip_prefix("<!-- ")?.strip_suffix(" -->")?,
            CommentSyntax::Hash => trimmed.strip_prefix("# ")?,
        };
        let rest = body.strip_prefix(self.tag.as_str())?.strip_prefix(':')?;
        // The classifier has checked the value. Exact markers also require canonical digits.
        let (version, rest) = rest.strip_prefix('v')?.split_at_checked(digits)?;
        if version.len() > 1 && version.starts_with('0') {
            return None;
        }
        let rest = rest.strip_prefix(" machine ")?;
        let (id, which) = rest.split_once(' ')?;
        match which {
            "begin" => Some(MarkerCandidate::Begin(id)),
            "end" => Some(MarkerCandidate::End(id)),
            _ => None,
        }
    }

    /// Checks that `text` holds no marker-shaped line, as a base or a section body must not.
    pub fn check_text(&self, text: &str) -> Result<(), MarkerInText> {
        let remaining = self.marker_search_tail(text);
        let skipped = text.len() - remaining.len();
        match lines(remaining).find(|(_, line)| self.candidate(line).is_some()) {
            Some((n, line)) => Err(MarkerInText { line: absolute_line_number(text, skipped, n), text: line.to_owned() }),
            None => Ok(()),
        }
    }

    /// The suffix starting before the first possible marker-shaped line.
    pub(crate) fn marker_search_tail<'a>(&self, text: &'a str) -> &'a str {
        let opener_start = match self.syntax {
            CommentSyntax::Html => '<',
            CommentSyntax::Hash => '#',
        };
        // A marker-shaped line contains both the comment opener and the colon after its tag.
        marker_search_tail(text, |prefix| prefix.contains(opener_start) && prefix.contains(':'))
    }
}

/// Skip complete lines whose prefix contains no possible marker. Leave long lines to the parser.
pub(crate) fn marker_search_tail(mut remaining: &str, may_contain_marker: impl Fn(&str) -> bool) -> &str {
    const SCAN_BYTES: usize = 8 * 1024;
    loop {
        let limit = remaining.floor_char_boundary(remaining.len().min(SCAN_BYTES));
        let prefix = remaining.get(..limit).unwrap_or_default();
        if may_contain_marker(prefix) {
            break;
        }
        if limit == remaining.len() {
            return "";
        }
        let Some(last_break) = prefix.rfind('\n') else { break };
        remaining = remaining.get(last_break + 1..).unwrap_or_default();
    }

    remaining
}

/// Translate the one-based line number of a suffix back to the original text.
pub(crate) fn absolute_line_number(text: &str, skipped: usize, line: usize) -> usize {
    let prefix = text.get(..skipped).unwrap_or_default();
    memchr::memchr_iter(b'\n', prefix.as_bytes()).count() + line
}

/// The lines of `text` with their numbers from 1, without their line breaks (`\n` or `\r\n`).
fn lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.split_inclusive('\n').enumerate().map(|(i, line)| (i + 1, strip_break(line)))
}

/// `line` without a trailing `\n` or `\r\n`.
pub(crate) fn strip_break(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

impl fmt::Display for TagError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the marker tag is empty"),
            Self::TooLong => write!(f, "the marker tag is longer than {MAX_TAG_BYTES} bytes"),
            Self::Character(c) => write!(f, "the marker tag holds {c:?}; it takes lowercase ASCII letters, digits and `-`, starting with a letter"),
        }
    }
}

impl std::error::Error for TagError {}

impl fmt::Display for MarkerInText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {} is in the section marker syntax: {}", self.line, self.text)
    }
}

impl std::error::Error for MarkerInText {}
