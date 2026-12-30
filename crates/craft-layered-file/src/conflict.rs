//! What a managed file's state is after a change, and the user's choices for a conflict.

use std::fmt;

use crate::device::DeviceId;
use crate::diff3::{DiffError, Hunk, MINE_MARK, Merged, THEIRS_MARK, diff3, merge};
use crate::fs::Expect;
use crate::hash::ContentHash;
use crate::layout::{ComposeError, Damaged, FileParts, MAX_FILE_BYTES, Scope, read_parts, validate_shared_composition};
use crate::marker::{BOM, Markers, absolute_line_number, marker_search_tail, strip_break};

/// The state of a managed file, from [`assess`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Assessment {
    /// The file and the item both hold the text last written.
    Clean,
    /// The file and the item both changed, to the same text. Nothing needs writing; the caller
    /// records the file's new hash.
    Converged,
    /// Only the item changed. The new text waits for the user's review before it is written.
    Incoming,
    /// The file changed, or was deleted, outside the program. Nothing is written until the user
    /// picks a [`Choice`].
    Review(Conflict),
}

/// Compares the file on disk and the item with the text last written to the file.
///
/// `last_written` is the text of the last write, `disk` the file's text now (`None` when the
/// file is missing), and `item` the text the item says the file should hold now.
/// `theirs_device` is the device that wrote the item's change, when another device did.
pub fn assess(last_written: &str, disk: Option<&str>, item: &str, theirs_device: Option<DeviceId>) -> Assessment {
    match disk {
        Some(d) if d == last_written && item == last_written => Assessment::Clean,
        Some(d) if d == last_written => Assessment::Incoming,
        Some(d) if d == item => Assessment::Converged,
        _ => {
            Assessment::Review(Conflict { ancestor: last_written.to_owned(), mine: disk.map(str::to_owned), theirs: item.to_owned(), theirs_device })
        }
    }
}

/// A file that changed outside the program, perhaps while the item changed too.
///
/// *Mine* is the file on this device, and *theirs* is the item's text. The ancestor is the text
/// last written to the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    ancestor: String,
    mine: Option<String>,
    theirs: String,
    theirs_device: Option<DeviceId>,
}

/// What kind of change a [`Conflict`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConflictKind {
    /// The file was deleted outside the program.
    Missing,
    /// The file changed outside the program, and the item did not change.
    LocalEdit,
    /// The file and the item both changed, to different texts.
    Both,
}

/// The user's choice for a [`Conflict`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Choice {
    /// Keep the file on this device as it is: the item takes its text, or, for a deleted file,
    /// the device stops managing it.
    KeepMine,
    /// Write the item's text to the file.
    TakeTheirs,
    /// Write this merged text to the file and the item.
    Merge(String),
    /// Keep both texts, each as the section of the device that wrote it, under an empty shared
    /// base.
    KeepBoth,
}

/// What the caller does to carry out a [`Choice`], from [`Conflict::resolve`].
///
/// [`Resolution::Adopt`] and [`Resolution::Unmanage`] write no file, so no checked write finds a
/// file that changed while the user chose. Before carrying one out, the caller reads the file
/// again and assesses it anew when it no longer holds what [`Conflict::expect`] says.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Resolution {
    /// The item takes this text, which the file already holds. Nothing is written.
    Adopt(String),
    /// The file stays deleted, and this device stops managing it. The item is unchanged.
    Unmanage,
    /// Write this text to the file, checked against [`Conflict::expect`], and the item takes it.
    Write(String),
    /// The item becomes a shared base with machine sections: `base`, and each device's text,
    /// without its markers, as its section. `base` is empty, or a byte order mark when either
    /// text started with one; the sections do not start with one. The caller composes this
    /// device's file and writes it, checked against [`Conflict::expect`].
    Sections {
        /// The shared base.
        base: String,
        /// This device and its section.
        mine: (DeviceId, String),
        /// The other device and its section.
        theirs: (DeviceId, String),
    },
}

/// Why [`Conflict::resolve`] refused a choice.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ResolveError {
    /// The file on disk does not read as a file of its scope for this device: a marker in a scope
    /// without sections, or damaged markers. No choice applies until the user repairs or deletes
    /// the file and the caller assesses it again.
    FileDamaged(Damaged),
    /// The item's text or the merged text does not read as a file of its scope for this device.
    Damaged(Damaged),
    /// The merged text still holds a conflict mark line ([`MINE_MARK`] or [`THEIRS_MARK`]).
    UnresolvedConflict {
        /// The line's number, counted from 1.
        line: usize,
    },
    /// Keep both needs the item's change to come from another device.
    NeedsTwoDevices,
    /// Keep both needs the file on this device, which is missing.
    FileMissing,
    /// The file on disk, the text to write, or a device's file that keep both composes, is larger
    /// than [`MAX_FILE_BYTES`].
    TooLarge,
    /// Keep both could not compose a device's file.
    Compose(ComposeError),
}

impl Conflict {
    /// A conflict between the file on this device (`mine`, `None` when missing) and the item's
    /// text (`theirs`, written by `theirs_device` when another device wrote it), against the
    /// text last written (`ancestor`).
    pub fn new(ancestor: String, mine: Option<String>, theirs: String, theirs_device: Option<DeviceId>) -> Self {
        Self { ancestor, mine, theirs, theirs_device }
    }

    /// What kind of change this is.
    pub fn kind(&self) -> ConflictKind {
        match &self.mine {
            None => ConflictKind::Missing,
            Some(_) if self.theirs == self.ancestor => ConflictKind::LocalEdit,
            Some(_) => ConflictKind::Both,
        }
    }

    /// The text last written to the file.
    pub fn ancestor(&self) -> &str {
        &self.ancestor
    }

    /// The file's text on this device, or `None` when it is missing.
    pub fn mine(&self) -> Option<&str> {
        self.mine.as_deref()
    }

    /// The item's text.
    pub fn theirs(&self) -> &str {
        &self.theirs
    }

    /// The device that wrote the item's change, when another device did.
    pub fn theirs_device(&self) -> Option<&DeviceId> {
        self.theirs_device.as_ref()
    }

    /// What the file must still hold when a resolution is carried out: the text this conflict saw,
    /// or no file. A file that changed again since then is a new conflict.
    pub fn expect(&self) -> Expect {
        match &self.mine {
            Some(text) => Expect::Hash(ContentHash::of(text.as_bytes())),
            None => Expect::Absent,
        }
    }

    /// The three-way line diff of the file (empty when missing) and the item against the text
    /// last written.
    pub fn diff(&self) -> Result<Vec<Hunk<'_>>, DiffError> {
        diff3(&self.ancestor, self.mine.as_deref().unwrap_or_default(), &self.theirs)
    }

    /// A starting text for [`Choice::Merge`]: the merge of both sides, with each conflict
    /// between mark lines for the user to settle.
    pub fn merge_draft(&self) -> Result<Merged, DiffError> {
        merge(&self.ancestor, self.mine.as_deref().unwrap_or_default(), &self.theirs)
    }

    /// What to do for `choice`, for a file of `scope` on this `device`. The texts are whole
    /// files, markers included. Every text the resolution keeps must read as a file of `scope`
    /// for `device` ([`crate::read_file`]), and a merged text must hold no conflict mark line. The file
    /// on disk, when there is one, must read back too, whatever the choice, so nothing is written
    /// over a file whose markers are damaged ([`ResolveError::FileDamaged`]).
    pub fn resolve(&self, choice: Choice, scope: Scope, device: &DeviceId, markers: &Markers) -> Result<Resolution, ResolveError> {
        let mine_parts = self.mine.as_deref().map(|text| resolution_parts(scope, text, device, markers)).transpose().map_err(|e| match e {
            ResolveError::Damaged(d) => ResolveError::FileDamaged(d),
            other => other,
        })?;
        match choice {
            Choice::KeepMine => Ok(self.mine.clone().map_or(Resolution::Unmanage, Resolution::Adopt)),
            Choice::TakeTheirs => {
                resolution_parts(scope, &self.theirs, device, markers)?;
                Ok(Resolution::Write(self.theirs.clone()))
            }
            Choice::Merge(text) => {
                if let Some(line) = unresolved_line(&text) {
                    return Err(ResolveError::UnresolvedConflict { line });
                }
                resolution_parts(scope, &text, device, markers)?;
                Ok(Resolution::Write(text))
            }
            Choice::KeepBoth => {
                let mine = mine_parts.ok_or(ResolveError::FileMissing)?;
                let theirs_device = self.theirs_device.clone().filter(|d| d != device).ok_or(ResolveError::NeedsTwoDevices)?;
                let (mine_bom, mine_body) = body(mine);
                let (theirs_bom, theirs_body) = body(resolution_parts(scope, &self.theirs, device, markers)?);
                let base = if mine_bom || theirs_bom { BOM.to_string() } else { String::new() };
                let (mine, theirs) = ((device.clone(), mine_body), (theirs_device, theirs_body));
                // Each device's file must still be composable once its markers are added.
                for (d, section) in [&mine, &theirs] {
                    validate_shared_composition(&base, section, d, markers).map_err(|e| match e {
                        ComposeError::TooLarge => ResolveError::TooLarge,
                        other => ResolveError::Compose(other),
                    })?;
                }
                Ok(Resolution::Sections { base, mine, theirs })
            }
        }
    }
}

fn unresolved_line(text: &str) -> Option<usize> {
    let is_marker = |line: &str| matches!(strip_break(line).trim_start_matches(BOM).trim_end(), MINE_MARK | THEIRS_MARK);
    // Keep an unresolved marker at the start cheap to reject without scanning the chunk first.
    let prefix = text.get(..text.floor_char_boundary(text.len().min(128))).unwrap_or_default();
    let mut remaining = text;
    if let Some((first, rest)) = prefix.split_once('\n') {
        if is_marker(first) {
            return Some(1);
        }
        remaining = text.get(prefix.len() - rest.len()..).unwrap_or_default();
    }
    let remaining = marker_search_tail(remaining, |prefix| prefix.contains(MINE_MARK) || prefix.contains(THEIRS_MARK));
    let line = remaining.split_inclusive('\n').position(is_marker)?;
    Some(absolute_line_number(text, text.len() - remaining.len(), line + 1))
}

fn resolution_parts<'a>(scope: Scope, text: &'a str, device: &DeviceId, markers: &Markers) -> Result<FileParts<'a>, ResolveError> {
    if text.len() > MAX_FILE_BYTES {
        return Err(ResolveError::TooLarge);
    }
    read_parts(scope, text, device, markers).map_err(ResolveError::Damaged)
}

/// A file's text without its markers and without a byte order mark at its start, and whether it
/// had one.
fn body(parts: FileParts<'_>) -> (bool, String) {
    let mut text = [parts.before, parts.section.unwrap_or_default(), parts.after];
    let has_bom = if let Some(first) = text.iter_mut().find(|part| !part.is_empty())
        && let Some(rest) = first.strip_prefix(BOM)
    {
        *first = rest;
        true
    } else {
        false
    };
    (has_bom, text.concat())
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FileDamaged(d) => write!(f, "the file on disk is damaged: {d}"),
            Self::Damaged(d) => d.fmt(f),
            Self::Compose(e) => e.fmt(f),
            Self::UnresolvedConflict { line } => write!(f, "line {line} is a conflict mark; settle the conflict first"),
            Self::NeedsTwoDevices => f.write_str("keeping both needs a change from another device"),
            Self::FileMissing => f.write_str("keeping both needs the file on this device, which is missing"),
            Self::TooLarge => write!(f, "the text is larger than {MAX_FILE_BYTES} bytes"),
        }
    }
}

impl std::error::Error for ResolveError {}
