//! Scopes, composition of the file one device writes, and reading a file back into its parts.

use std::fmt;

use crate::device::DeviceId;
use crate::marker::{BOM, MarkerCandidate, MarkerInText, Markers, absolute_line_number, strip_break};

/// The most bytes a managed file holds. A larger file is shown, not managed.
pub const MAX_FILE_BYTES: usize = 1 << 20;

/// What each device writes to a managed file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Scope {
    /// Each device writes its own text, which no other device receives.
    MachineSpecific,
    /// Every device writes the same text.
    Synced,
    /// Every device writes the shared base, followed by its own section between markers.
    SharedBase,
}

/// Why [`compose`] refused its input.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ComposeError {
    /// The base, or the whole text of a scope without sections, holds a marker-shaped line.
    MarkerInBase(MarkerInText),
    /// The section holds a marker-shaped line.
    MarkerInSection(MarkerInText),
    /// A section was given for a scope other than [`Scope::SharedBase`].
    SectionOutsideSharedBase,
    /// The composed file would be larger than [`MAX_FILE_BYTES`].
    TooLarge,
}

/// The file one device writes.
///
/// For [`Scope::MachineSpecific`] and [`Scope::Synced`] the file is `base`, and `section` must be
/// empty. For [`Scope::SharedBase`] it is `base`, then `device`'s begin marker, `section` and the
/// end marker, each on its own lines. A base or section that does not end with a line break gets
/// one, except a base that is only a byte order mark, which stays in front of the begin marker.
/// The markers use `\r\n` when the base or the section does. An empty section still
/// writes both markers, so the device's place in the file stays marked.
pub fn compose(scope: Scope, base: &str, section: &str, device: &DeviceId, markers: &Markers) -> Result<String, ComposeError> {
    if scope == Scope::SharedBase {
        return Ok(shared_composition(base, section, device, markers)?.render(device, markers));
    }
    if !section.is_empty() {
        return Err(ComposeError::SectionOutsideSharedBase);
    }
    validate_base(base, section, markers)?;
    Ok(base.to_owned())
}

pub(crate) fn validate_shared_composition(base: &str, section: &str, device: &DeviceId, markers: &Markers) -> Result<(), ComposeError> {
    shared_composition(base, section, device, markers).map(|_| ())
}

fn validate_base(base: &str, section: &str, markers: &Markers) -> Result<(), ComposeError> {
    if base.len().saturating_add(section.len()) > MAX_FILE_BYTES {
        return Err(ComposeError::TooLarge);
    }
    markers.check_text(base).map_err(ComposeError::MarkerInBase)
}

fn shared_composition<'a>(base: &'a str, section: &'a str, device: &DeviceId, markers: &Markers) -> Result<SharedComposition<'a>, ComposeError> {
    validate_base(base, section, markers)?;
    markers.check_text(section).map_err(ComposeError::MarkerInSection)?;
    let newline = if base.contains("\r\n") || section.contains("\r\n") { "\r\n" } else { "\n" };
    let base_break = base_final_break(base, newline);
    let section_break = final_break(section, newline);
    let length = base.len()
        + base_break.len()
        + markers.line_len(device, "begin")
        + newline.len()
        + section.len()
        + section_break.len()
        + markers.line_len(device, "end")
        + newline.len();
    if length > MAX_FILE_BYTES {
        return Err(ComposeError::TooLarge);
    }
    Ok(SharedComposition { base, section, newline, base_break, section_break, length })
}

struct SharedComposition<'a> {
    base: &'a str,
    section: &'a str,
    newline: &'static str,
    base_break: &'static str,
    section_break: &'static str,
    length: usize,
}

impl SharedComposition<'_> {
    fn render(self, device: &DeviceId, markers: &Markers) -> String {
        let mut text = String::with_capacity(self.length);
        text.push_str(self.base);
        text.push_str(self.base_break);
        markers.write_line(&mut text, device, "begin");
        text.push_str(self.newline);
        text.push_str(self.section);
        text.push_str(self.section_break);
        markers.write_line(&mut text, device, "end");
        text.push_str(self.newline);
        text
    }
}

/// The break before the begin marker. A base of only byte order marks stays on its line.
fn base_final_break<'a>(base: &str, nl: &'a str) -> &'a str {
    if base.trim_start_matches(BOM).is_empty() { "" } else { final_break(base, nl) }
}

fn final_break<'a>(text: &str, nl: &'a str) -> &'a str {
    if !text.is_empty() && !text.ends_with('\n') { nl } else { "" }
}

/// A managed file read back into its parts by [`read_file`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parts {
    /// The text before the device's begin marker, or the whole file when it has no section.
    pub before: String,
    /// The device's section, without its markers, or `None` when the file has no section.
    pub section: Option<String>,
    /// The text after the device's end marker.
    pub after: String,
}

/// How a file's markers are damaged, from [`read_file`]. Nothing is written to such a file.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DamageKind {
    /// A marker in a file whose scope has no sections.
    MarkerOutsideSharedBase,
    /// A marker of another version.
    UnknownVersion,
    /// A marker-shaped line that is not a begin or end marker.
    Unreadable,
    /// A marker of another device.
    OtherDevice(DeviceId),
    /// A begin marker inside the section, or a second section.
    Repeated,
    /// An end marker before any begin marker.
    EndWithoutBegin,
    /// A begin marker with no end marker after it.
    BeginWithoutEnd,
    /// A `#` line in the marker shape, but with white space in front, in a shared-base file that
    /// has no section. The white space makes the line ordinary text, so the section it marked
    /// would read as part of the base.
    Indented,
}

/// The damaged marker that stopped [`read_file`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Damaged {
    /// What is wrong.
    pub kind: DamageKind,
    /// The line's number, counted from 1.
    pub line: usize,
    /// The line, without its line break.
    pub text: String,
}

/// Reads a managed file of `scope` as `device` wrote it.
///
/// A file of [`Scope::MachineSpecific`] or [`Scope::Synced`] has no markers: its whole text is
/// [`Parts::before`], and any marker-shaped line is damage. A [`Scope::SharedBase`] file holds at
/// most one section, `device`'s own; a marker of another device or version, an unreadable
/// marker, a second begin or end marker, or an unpaired one is damage. A file with no markers at
/// all reads with no section. An indented `#` line in the marker shape is ordinary text, except
/// in a [`Scope::SharedBase`] file with no section, where it is [`DamageKind::Indented`]. A byte
/// order mark (U+FEFF) in front of a marker does not stop the line from being read as one; at the
/// start of the file it stays in [`Parts::before`].
pub fn read_file(scope: Scope, file: &str, device: &DeviceId, markers: &Markers) -> Result<Parts, Damaged> {
    read_parts(scope, file, device, markers).map(FileParts::into_owned)
}

pub(crate) struct FileParts<'a> {
    pub(crate) before: &'a str,
    pub(crate) section: Option<&'a str>,
    pub(crate) after: &'a str,
}

impl FileParts<'_> {
    fn into_owned(self) -> Parts {
        Parts { before: self.before.to_owned(), section: self.section.map(str::to_owned), after: self.after.to_owned() }
    }
}

pub(crate) fn read_parts<'a>(scope: Scope, file: &'a str, device: &DeviceId, markers: &Markers) -> Result<FileParts<'a>, Damaged> {
    enum At<'a> {
        Before,
        /// Inside the section, which starts at this byte offset after the begin marker on this
        /// line.
        Inside(usize, usize, &'a str),
    }
    let mut at = At::Before;
    let mut before_end = file.len();
    let remaining = markers.marker_search_tail(file);
    let skipped = file.len() - remaining.len();
    let mut offset = skipped;
    for (i, raw) in remaining.split_inclusive('\n').enumerate() {
        let n = i + 1;
        let next = offset + raw.len();
        let line = strip_break(raw);
        if let Some(kind) = markers.candidate(line) {
            let damaged = |kind| Damaged { kind, line: absolute_line_number(file, skipped, n), text: line.to_owned() };
            if scope != Scope::SharedBase {
                return Err(damaged(DamageKind::MarkerOutsideSharedBase));
            }
            match (device_marker(kind, device).map_err(damaged)?, &at) {
                (DeviceMarker::Begin, At::Before) => {
                    // A byte order mark at the start of the file stays with the text before the
                    // section, so the file reads back as it was written.
                    before_end = if offset == 0 { line.len() - line.trim_start_matches(BOM).len() } else { offset };
                    at = At::Inside(next, n, line);
                }
                (DeviceMarker::End, At::Inside(start, _, _)) => {
                    let after = file.get(next..).unwrap_or_default();
                    if !after.is_empty() {
                        check_trailing_markers(file, after, device, markers)?;
                    }
                    let before = file.get(..before_end).unwrap_or_default();
                    let section = Some(file.get(*start..offset).unwrap_or_default());
                    return Ok(FileParts { before, section, after });
                }
                (DeviceMarker::End, At::Before) => return Err(damaged(DamageKind::EndWithoutBegin)),
                (DeviceMarker::Begin, At::Inside(..)) => return Err(damaged(DamageKind::Repeated)),
            }
        }
        offset = next;
    }
    if let At::Inside(_, line, text) = at {
        return Err(Damaged { kind: DamageKind::BeginWithoutEnd, line: absolute_line_number(file, skipped, line), text: text.to_owned() });
    }
    // `compose` always writes the markers unindented, so in a file without a section an indented
    // one was changed outside the program.
    if scope == Scope::SharedBase
        && let Some((n, line)) = markers.first_indented_marker(remaining)
    {
        return Err(Damaged { kind: DamageKind::Indented, line: absolute_line_number(file, skipped, n), text: line.to_owned() });
    }
    Ok(FileParts { before: file, section: None, after: "" })
}

enum DeviceMarker {
    Begin,
    End,
}

fn device_marker(marker: MarkerCandidate<'_>, device: &DeviceId) -> Result<DeviceMarker, DamageKind> {
    match marker {
        MarkerCandidate::UnknownVersion => Err(DamageKind::UnknownVersion),
        MarkerCandidate::Unreadable => Err(DamageKind::Unreadable),
        // An exact match can reuse the current device ID's validation.
        MarkerCandidate::Begin(id) | MarkerCandidate::End(id) if id != device.as_str() => {
            Err(DeviceId::parse(id).map(DamageKind::OtherDevice).unwrap_or(DamageKind::Unreadable))
        }
        MarkerCandidate::Begin(_) => Ok(DeviceMarker::Begin),
        MarkerCandidate::End(_) => Ok(DeviceMarker::End),
    }
}

fn check_trailing_markers(file: &str, after: &str, device: &DeviceId, markers: &Markers) -> Result<(), Damaged> {
    let remaining = markers.marker_search_tail(after);
    let skipped = file.len() - remaining.len();
    for (i, raw) in remaining.split_inclusive('\n').enumerate() {
        let line = strip_break(raw);
        if let Some(marker) = markers.candidate(line) {
            let kind = device_marker(marker, device).err().unwrap_or(DamageKind::Repeated);
            return Err(Damaged { kind, line: absolute_line_number(file, skipped, i + 1), text: line.to_owned() });
        }
    }
    Ok(())
}

/// What changed in a managed file since its last write, from [`local_edit`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LocalEdit {
    /// The file reads as it was written.
    None,
    /// Only the text inside the device's section changed: the new section text.
    Section(String),
    /// The file of a scope without sections changed: its new text.
    Whole(String),
    /// Text outside the section changed. The user chooses whether the edit belongs to the base
    /// ([`Parts::into_base`]) or to the device's section ([`Parts::into_section`]).
    Outside(Parts),
}

/// Compares the file on disk with the base and section last written to it.
///
/// `base` and `section` are the parts [`compose`] was given for the last write.
pub fn local_edit(scope: Scope, base: &str, section: &str, file: &str, device: &DeviceId, markers: &Markers) -> Result<LocalEdit, Damaged> {
    let parts = read_parts(scope, file, device, markers)?;
    if scope != Scope::SharedBase {
        return Ok(if file == base { LocalEdit::None } else { LocalEdit::Whole(parts.before.to_owned()) });
    }
    let base_needs_break = !base_final_break(base, "\n").is_empty();
    let section_needs_break = !final_break(section, "\n").is_empty();
    let nl = if (base_needs_break || section_needs_break) && (base.contains("\r\n") || section.contains("\r\n")) { "\r\n" } else { "\n" };
    let base_break = if base_needs_break { nl } else { "" };
    let section_break = if section_needs_break { nl } else { "" };
    if parts.before.strip_prefix(base) != Some(base_break) || !parts.after.is_empty() {
        return Ok(LocalEdit::Outside(parts.into_owned()));
    }
    match parts.section {
        Some(s) if s.strip_prefix(section) == Some(section_break) => Ok(LocalEdit::None),
        Some(s) => Ok(LocalEdit::Section(s.to_owned())),
        None => Ok(LocalEdit::Outside(parts.into_owned())),
    }
}

impl Parts {
    /// The edit assigned to the base: the base becomes the text outside the section, and the
    /// section stays as the file holds it. Returns `(base, section)`.
    pub fn into_base(self) -> (String, String) {
        let base = append_text(self.before, self.after);
        (base, self.section.unwrap_or_default())
    }

    /// The edit assigned to the device's section, when the text before the section still starts
    /// with the last written `base`: the base stays, and the text added after it, the section and
    /// the text after the section become the section. A byte order mark at the start of the file
    /// is not compared and does not move into the section: the returned base starts with one
    /// exactly when the file does. Returns `(base, section)`, or `None` when the edit changed the
    /// base itself, which only [`Parts::into_base`] can take.
    pub fn into_section(self, base: &str) -> Option<(String, String)> {
        let (bom, before) = match self.before.strip_prefix(BOM) {
            Some(rest) => (true, rest),
            None => (false, self.before.as_str()),
        };
        let base = base.strip_prefix(BOM).unwrap_or(base);
        let tail = before.strip_prefix(base)?;
        let added = ["\n", "\r\n"].iter().find_map(|nl| tail.strip_prefix(base_final_break(base, nl)))?;
        let section = if added.is_empty() {
            append_text(self.section.unwrap_or_default(), self.after)
        } else {
            [added, self.section.as_deref().unwrap_or_default(), &self.after].concat()
        };
        let base = if bom { format!("{BOM}{base}") } else { base.to_owned() };
        Some((base, section))
    }
}

fn append_text(mut text: String, suffix: String) -> String {
    if text.is_empty() {
        return suffix;
    }
    text.push_str(&suffix);
    text
}

impl fmt::Display for ComposeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MarkerInBase(m) => write!(f, "the base: {m}"),
            Self::MarkerInSection(m) => write!(f, "the section: {m}"),
            Self::SectionOutsideSharedBase => f.write_str("only a shared base with machine sections has sections"),
            Self::TooLarge => write!(f, "the file would be larger than {MAX_FILE_BYTES} bytes"),
        }
    }
}

impl std::error::Error for ComposeError {}

impl fmt::Display for Damaged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match &self.kind {
            DamageKind::MarkerOutsideSharedBase => "a section marker in a file without sections".to_owned(),
            DamageKind::UnknownVersion => "a section marker of an unknown version".to_owned(),
            DamageKind::Unreadable => "an unreadable section marker".to_owned(),
            DamageKind::OtherDevice(id) => format!("a section marker of device {id}"),
            DamageKind::Repeated => "a repeated section marker".to_owned(),
            DamageKind::EndWithoutBegin => "an end marker with no begin marker before it".to_owned(),
            DamageKind::BeginWithoutEnd => "a begin marker with no end marker after it".to_owned(),
            DamageKind::Indented => "no section, and a line in the section marker syntax with white space in front of it".to_owned(),
        };
        write!(f, "line {}: {what}: {}", self.line, self.text)
    }
}

impl std::error::Error for Damaged {}
