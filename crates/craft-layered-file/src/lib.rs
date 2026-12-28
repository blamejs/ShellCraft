//! Text files assembled from a shared base and per-device sections, written so that an edit made
//! outside the program is not overwritten without the user's choice, except for a write by another
//! program that lands between the last check and the replacement (see [`write_checked`]).
//! Programs that write the same file at the same time must coordinate to rule that out.
//!
//! A managed file has a [`Scope`]: each device writes its own text, every device writes the same
//! text, or every device writes a shared base followed by its own section between markers. The
//! markers are comment lines in the file's [`CommentSyntax`], so the programs that read the file
//! skip them, and they name the section's device by its [`DeviceId`] only.
//!
//! - [`compose`] builds the file one device writes, and refuses a base or section that holds a
//!   line in the marker shape. [`read_file`] reads a file back into its parts, and reports a
//!   marker of another device, of an unknown version, unreadable or unpaired as [`Damaged`].
//!   [`local_edit`] tells whether an outside edit touched only the device's section.
//! - [`write_checked`] reads the file again before every write and writes only when its
//!   [`ContentHash`] is that of the last write, through a [`ManagedFileFs`]. [`RealFs`] replaces
//!   files atomically through `craft-atomic`. A write by another program that lands between the
//!   last check and the replacement is overwritten, and the next write's check finds a change
//!   made after it.
//! - [`assess`] compares the file and the item with the last written text, and a [`Conflict`]
//!   offers its three-way line diff ([`diff3`]), a merge draft ([`merge`]) and the four
//!   [`Choice`]s: keep mine, take theirs, merge, and keep both as machine sections.
//!
//! Every function except [`RealFs`]'s and [`write_checked`] runs on the caller's thread and does
//! no I/O. [`write_checked`] reads and writes through the [`ManagedFileFs`] it is given, so with
//! [`RealFs`] it does file I/O and can block on the file system. Composition,
//! reading a file back and hashing take time linear in the file. [`diff3`] uses the Myers
//! algorithm, whose time grows with the product of the text's length and the number of changed
//! lines, so its texts are capped at [`MAX_DIFF_LINES`] lines each.

mod conflict;
mod device;
mod diff3;
mod fs;
mod hash;
mod layout;
mod marker;

pub use conflict::{Assessment, Choice, Conflict, ConflictKind, Resolution, ResolveError, assess};
pub use device::{DeviceId, DeviceIdError, MAX_DEVICE_ID_BYTES};
pub use diff3::{DiffError, Hunk, MAX_DIFF_LINES, MINE_MARK, Merged, SPLIT_MARK, THEIRS_MARK, diff3, merge};
#[cfg(not(target_arch = "wasm32"))]
pub use fs::RealFs;
pub use fs::{Expect, Found, ManagedFileFs, WriteOutcome, write_checked};
pub use hash::{ContentHash, HashError};
pub use layout::{ComposeError, DamageKind, Damaged, LocalEdit, MAX_FILE_BYTES, Parts, Scope, compose, local_edit, read_file};
pub use marker::{CommentSyntax, MARKER_VERSION, MAX_TAG_BYTES, MarkerInText, MarkerLine, Markers, TagError};
