//! The three-way line diff and merge.

use std::collections::HashSet;
use std::fmt;
use std::ops::Range;

use similar::{Algorithm, DiffTag, capture_diff_slices};

/// The most lines each text given to [`diff3`] or [`merge`] holds.
pub const MAX_DIFF_LINES: usize = 10_000;

/// The line that opens the conflict's own text in [`merge`]'s output.
pub const MINE_MARK: &str = "<<<<<<< mine";
/// The line between the two texts of a conflict in [`merge`]'s output.
pub const SPLIT_MARK: &str = "=======";
/// The line that closes the other side's text in [`merge`]'s output.
pub const THEIRS_MARK: &str = ">>>>>>> theirs";

/// One stretch of a three-way diff, from [`diff3`]. Each text is a run of whole lines, line
/// breaks included, borrowed from the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Hunk<'a> {
    /// Lines that all three texts hold.
    Same(&'a str),
    /// Lines only `mine` changed.
    Mine { ancestor: &'a str, mine: &'a str },
    /// Lines only `theirs` changed.
    Theirs { ancestor: &'a str, theirs: &'a str },
    /// Lines both sides changed in the same way.
    Both { ancestor: &'a str, text: &'a str },
    /// Lines both sides changed in different ways.
    Conflict { ancestor: &'a str, mine: &'a str, theirs: &'a str },
}

/// Why [`diff3`] or [`merge`] did not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiffError {
    /// A text holds more than [`MAX_DIFF_LINES`] lines.
    TooManyLines,
}

/// A merged text from [`merge`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Merged {
    /// The merged text, with each conflict between [`MINE_MARK`], [`SPLIT_MARK`] and
    /// [`THEIRS_MARK`] lines.
    pub text: String,
    /// The number of conflicts in the text.
    pub conflicts: usize,
}

/// A text split into lines, each with its line break.
struct Lines<'a> {
    text: &'a str,
    lines: Vec<&'a str>,
}

impl<'a> Lines<'a> {
    fn new(text: &'a str) -> Result<Self, DiffError> {
        // One line past the limit is enough to refuse the text, so a long text is not split whole.
        let lines: Vec<&str> = text.split_inclusive('\n').take(MAX_DIFF_LINES + 1).collect();
        if lines.len() > MAX_DIFF_LINES {
            return Err(DiffError::TooManyLines);
        }
        Ok(Self { text, lines })
    }

    fn len(&self) -> usize {
        self.lines.len()
    }

    /// The lines in `range` as one slice of the text.
    fn slice(&self, range: Range<usize>) -> &'a str {
        // Each line was sliced from text, so its address is at or after the text start.
        let start = self.text.as_ptr().addr();
        let at = |i: usize| self.lines.get(i).map_or(self.text.len(), |line| line.as_ptr().addr() - start);
        self.text.get(at(range.start)..at(range.end)).unwrap_or_default()
    }
}

/// One change of a side against the ancestor: the ancestor's lines `old` became the side's lines
/// `new`.
#[derive(Clone, Debug)]
struct Change {
    old: Range<usize>,
    new: Range<usize>,
}

/// The changes from `ancestor` to `side`, in order, with touching changes joined.
fn changes(ancestor: &Lines<'_>, side: &Lines<'_>) -> Vec<Change> {
    if let Some(replacement) = replacement(&ancestor.lines, &side.lines) {
        return replacement;
    }
    let mut out: Vec<Change> = Vec::new();
    for op in capture_diff_slices(Algorithm::Myers, &ancestor.lines, &side.lines) {
        let (tag, old, new) = op.as_tag_tuple();
        if tag == DiffTag::Equal {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.old.end == old.start && last.new.end == new.start => {
                last.old.end = old.end;
                last.new.end = new.end;
            }
            _ => out.push(Change { old, new }),
        }
    }
    out
}

const MAX_INTERIOR_ANCHORS: usize = 4;

/// Recognize a large replacement around short shared edges or a few unique interior lines.
fn replacement(ancestor: &[&str], side: &[&str]) -> Option<Vec<Change>> {
    const MIN_LINES: usize = 256;
    const MIN_LINES_WITH_ANCHOR: usize = 4_096;
    // Stop at a short run of shared edge lines. Most small edits are handled by the usual diff.
    const MAX_SHARED_EDGE: usize = 16;
    if ancestor.len().min(side.len()) < MIN_LINES {
        return None;
    }
    let prefix = ancestor.iter().zip(side).take(MAX_SHARED_EDGE + 1).take_while(|(a, b)| a == b).count();
    if prefix > MAX_SHARED_EDGE {
        return None;
    }
    let suffix = ancestor.iter().rev().zip(side.iter().rev()).take(MAX_SHARED_EDGE + 1).take_while(|(a, b)| a == b).count();
    if suffix > MAX_SHARED_EDGE {
        return None;
    }
    let old = prefix..ancestor.len() - suffix;
    let new = prefix..side.len() - suffix;
    if old.len().min(new.len()) < MIN_LINES {
        return None;
    }
    let old_lines = ancestor.get(old.clone())?;
    let new_lines = side.get(new.clone())?;
    let header = ancestor.get(..prefix)?;
    let footer = ancestor.get(old.end..)?;
    let anchors = match first_shared(old_lines, new_lines) {
        None => None,
        Some(line) if old_lines.len().min(new_lines.len()) >= MIN_LINES_WITH_ANCHOR => Some(ordered_shared(old_lines, new_lines, line)?),
        Some(_) => return None,
    };
    // A line that also matches an edge can move a hunk boundary. Let the ordinary diff resolve that.
    if (!header.is_empty() || !footer.is_empty()) && old_lines.iter().chain(new_lines).any(|line| header.contains(line) || footer.contains(line)) {
        return None;
    }
    let Some(anchors) = anchors else {
        return Some(vec![Change { old, new }]);
    };
    let mut changes = Vec::with_capacity(anchors.iter().flatten().count() + 1);
    let (mut old_start, mut new_start) = (old.start, new.start);
    for (old_offset, new_offset) in anchors.into_iter().flatten().chain(std::iter::once((old.len(), new.len()))) {
        let (old_end, new_end) = (old.start + old_offset, new.start + new_offset);
        if old_start != old_end || new_start != new_end {
            changes.push(Change { old: old_start..old_end, new: new_start..new_end });
        }
        (old_start, new_start) = (old_end + 1, new_end + 1);
    }
    Some(changes)
}

/// A shared line, found without indexing a whole input when the overlap is near the start.
fn first_shared<'a>(ancestor: &[&'a str], side: &[&'a str]) -> Option<&'a str> {
    let (shorter, longer) = if ancestor.len() <= side.len() { (ancestor, side) } else { (side, ancestor) };
    // Walk both inputs together so a shared line can end the search before indexing either file.
    let mut shorter_seen = HashSet::new();
    let mut longer_seen = HashSet::new();
    for (&shorter_line, &longer_line) in shorter.iter().zip(longer) {
        if shorter_line == longer_line || longer_seen.contains(shorter_line) {
            return Some(shorter_line);
        }
        if shorter_seen.contains(longer_line) {
            return Some(longer_line);
        }
        shorter_seen.insert(shorter_line);
        longer_seen.insert(longer_line);
    }
    longer.iter().skip(shorter.len()).copied().find(|line| shorter_seen.contains(line))
}

/// Ordered positions of every shared line when each occurs once in each input.
fn ordered_shared<'a>(ancestor: &[&'a str], side: &[&'a str], first: &'a str) -> Option<[Option<(usize, usize)>; MAX_INTERIOR_ANCHORS]> {
    let mut positions = [None; MAX_INTERIOR_ANCHORS];
    let mut lines = [None; MAX_INTERIOR_ANCHORS];
    let (mut old_start, mut new_start) = (0, 0);
    let mut next = Some(first);
    for (position, value) in positions.iter_mut().zip(&mut lines) {
        let Some(line) = next else { break };
        let old = old_start + ancestor.get(old_start..)?.iter().position(|candidate| *candidate == line)?;
        let new = new_start + side.get(new_start..)?.iter().position(|candidate| *candidate == line)?;
        *position = Some((old, new));
        *value = Some(line);
        (old_start, new_start) = (old + 1, new + 1);
        let old_tail = ancestor.get(old_start..)?;
        let new_tail = side.get(new_start..)?;
        if old_tail.get(..=MAX_INTERIOR_ANCHORS).is_some_and(|run| new_tail.starts_with(run)) {
            return None;
        }
        next = first_shared(old_tail, new_tail);
    }
    // A dense set of common lines belongs on the ordinary path. Repeats can permit other alignments.
    if next.is_some()
        || lines.iter().flatten().any(|line| {
            ancestor.iter().filter(|value| **value == *line).nth(1).is_some() || side.iter().filter(|value| **value == *line).nth(1).is_some()
        })
    {
        return None;
    }
    // Matches encountered out of order were not in both suffixes. Reject any such cases.
    let is_anchor = |value: &str| lines.contains(&Some(value));
    let other_lines: HashSet<_> = ancestor.iter().copied().filter(|value| !is_anchor(value)).collect();
    (!side.iter().any(|value| !is_anchor(value) && other_lines.contains(value))).then_some(positions)
}

/// The side's text for the ancestor's lines `group`, given the side's changes inside it.
fn side_text<'a>(ancestor: &Lines<'a>, side: &Lines<'a>, group: &Range<usize>, inside: &[Change]) -> (bool, &'a str) {
    match (inside.first(), inside.last()) {
        (Some(first), Some(last)) => {
            let lo = first.new.start.saturating_sub(first.old.start.saturating_sub(group.start));
            let hi = last.new.end + group.end.saturating_sub(last.old.end);
            (true, side.slice(lo..hi))
        }
        _ => (false, ancestor.slice(group.clone())),
    }
}

/// The three-way line diff of `mine` and `theirs` against their common `ancestor`.
///
/// Changes of the two sides that overlap or touch in the ancestor, such as two insertions at the
/// same line, form one hunk. Each side's lines in order, read from the hunks (the ancestor's text
/// for [`Hunk::Same`] and for the other side's changes), give back that side's text.
pub fn diff3<'a>(ancestor: &'a str, mine: &'a str, theirs: &'a str) -> Result<Vec<Hunk<'a>>, DiffError> {
    let a = Lines::new(ancestor)?;
    // A byte-identical side shares the ancestor index and contributes no changes.
    let m = (mine != ancestor).then(|| Lines::new(mine)).transpose()?;
    // Agreeing edits also share the line index and the changes against the ancestor.
    let agree = m.is_some() && mine == theirs;
    let t = (!agree && theirs != ancestor).then(|| Lines::new(theirs)).transpose()?;
    let cm = m.as_ref().map_or_else(Vec::new, |side| changes(&a, side));
    let ct = t.as_ref().map_or_else(Vec::new, |side| changes(&a, side));
    let m = m.as_ref().unwrap_or(&a);
    let (t, ct) = if agree { (m, cm.as_slice()) } else { (t.as_ref().unwrap_or(&a), ct.as_slice()) };
    let (mut i, mut j, mut pos) = (0, 0, 0);
    let mut out = Vec::new();
    loop {
        let start = match (cm.get(i), ct.get(j)) {
            (None, None) => break,
            (Some(x), None) => x.old.start,
            (None, Some(y)) => y.old.start,
            (Some(x), Some(y)) => x.old.start.min(y.old.start),
        };
        if start > pos {
            out.push(Hunk::Same(a.slice(pos..start)));
        }
        let (i0, j0) = (i, j);
        let mut end = start;
        loop {
            let mut grew = false;
            while let Some(c) = cm.get(i).filter(|c| c.old.start <= end) {
                end = end.max(c.old.end);
                i += 1;
                grew = true;
            }
            while let Some(c) = ct.get(j).filter(|c| c.old.start <= end) {
                end = end.max(c.old.end);
                j += 1;
                grew = true;
            }
            if !grew {
                break;
            }
        }
        let group = start..end;
        let anc = a.slice(group.clone());
        let (mine_changed, mine_text) = side_text(&a, m, &group, cm.get(i0..i).unwrap_or_default());
        let (theirs_changed, theirs_text) = side_text(&a, t, &group, ct.get(j0..j).unwrap_or_default());
        out.push(match (mine_changed, theirs_changed) {
            (true, false) => Hunk::Mine { ancestor: anc, mine: mine_text },
            (false, _) => Hunk::Theirs { ancestor: anc, theirs: theirs_text },
            (true, true) if mine_text == theirs_text => Hunk::Both { ancestor: anc, text: mine_text },
            (true, true) => Hunk::Conflict { ancestor: anc, mine: mine_text, theirs: theirs_text },
        });
        pos = end;
    }
    if pos < a.len() {
        out.push(Hunk::Same(a.slice(pos..a.len())));
    }
    Ok(out)
}

/// Merges `mine` and `theirs` against their common `ancestor`: changes of one side are taken,
/// equal changes of both are taken once, and each conflict is written as a [`MINE_MARK`] line,
/// `mine`'s lines, a [`SPLIT_MARK`] line, `theirs`' lines and a [`THEIRS_MARK`] line.
pub fn merge(ancestor: &str, mine: &str, theirs: &str) -> Result<Merged, DiffError> {
    let mine_unchanged = mine == ancestor;
    let theirs_unchanged = theirs == ancestor;
    if mine_unchanged || theirs_unchanged || mine == theirs {
        return merge_agreement(ancestor, if mine_unchanged { theirs } else { mine }, mine_unchanged && theirs_unchanged);
    }
    let hunks = diff3(ancestor, mine, theirs)?;
    // A conflict can emit both sides. Reserve for those bytes, three marker lines and up to
    // three extra line breaks, using the larger newline size for the capacity estimate.
    const CONFLICT_MARKS_AND_BREAKS: usize = MINE_MARK.len() + SPLIT_MARK.len() + THEIRS_MARK.len() + 6 * "\r\n".len();
    let capacity = hunks
        .iter()
        .map(|hunk| match hunk {
            Hunk::Same(text) | Hunk::Mine { mine: text, .. } | Hunk::Theirs { theirs: text, .. } | Hunk::Both { text, .. } => text.len(),
            Hunk::Conflict { mine, theirs, .. } => mine.len().saturating_add(theirs.len()).saturating_add(CONFLICT_MARKS_AND_BREAKS),
        })
        .fold(0, usize::saturating_add);
    let mut newline = None;
    let mut text = String::with_capacity(capacity);
    let mut conflicts = 0;
    for hunk in hunks {
        match hunk {
            Hunk::Same(s) => text.push_str(s),
            Hunk::Mine { mine, .. } => text.push_str(mine),
            Hunk::Theirs { theirs, .. } => text.push_str(theirs),
            Hunk::Both { text: s, .. } => text.push_str(s),
            Hunk::Conflict { mine: mine_hunk, theirs: theirs_hunk, .. } => {
                let nl =
                    *newline.get_or_insert_with(|| if [ancestor, mine, theirs].iter().any(|text| text.contains("\r\n")) { "\r\n" } else { "\n" });
                conflicts += 1;
                end_line(&mut text, nl);
                for part in [MINE_MARK, nl, mine_hunk] {
                    text.push_str(part);
                }
                end_line(&mut text, nl);
                for part in [SPLIT_MARK, nl, theirs_hunk] {
                    text.push_str(part);
                }
                end_line(&mut text, nl);
                text.push_str(THEIRS_MARK);
                text.push_str(nl);
            }
        }
    }
    Ok(Merged { text, conflicts })
}

fn merge_agreement(ancestor: &str, text: &str, unchanged: bool) -> Result<Merged, DiffError> {
    let exceeds_line_limit = |input: &str| {
        if input.len() <= MAX_DIFF_LINES {
            return false;
        }
        let final_line = usize::from(!input.ends_with('\n'));
        // Count in blocks so newline-dense input can still be rejected before scanning it all.
        input
            .as_bytes()
            .chunks(16 * 1024)
            .try_fold(MAX_DIFF_LINES - final_line, |remaining, block| remaining.checked_sub(memchr::memchr_iter(b'\n', block).count()))
            .is_none()
    };
    if exceeds_line_limit(ancestor) || (!unchanged && exceeds_line_limit(text)) {
        return Err(DiffError::TooManyLines);
    }
    Ok(Merged { text: text.to_owned(), conflicts: 0 })
}

/// Ends the text's last line, so the next mark starts a line.
fn end_line(text: &mut String, nl: &str) {
    if !text.is_empty() && !text.ends_with('\n') {
        text.push_str(nl);
    }
}

impl fmt::Display for DiffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyLines => write!(f, "a text holds more than {MAX_DIFF_LINES} lines"),
        }
    }
}

impl std::error::Error for DiffError {}
