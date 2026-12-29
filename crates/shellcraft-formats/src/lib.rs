//! The registry of the formats ShellCraft writes.
//!
//! Every format that ShellCraft saves has a row in [`FORMATS`]: its name, the crate that writes it,
//! how a file of the format records its version, and the version this build writes. The code that
//! writes a format takes the marker and the version from the format's row; a crate that must not link
//! this one has a test that compares its own with the row. Each version from 1 to the current one has
//! fixtures in `tests/fixtures/<name>/v<N>/` in the crate that writes the format.
//! `cargo xtask formats` checks the rows, those folders and the format tags in the other crates'
//! sources.

/// The formats ShellCraft writes, one row each.
pub const FORMATS: &[Format] =
    &[Format { name: "vault-database", owner: "shellcraft-vault-worker", marker: Marker::VersionTable("schema_version"), current: 1 }];

/// A format that ShellCraft writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    /// The format's name: lowercase ASCII letters and digits in groups joined by single dashes, with a
    /// last group that is not all digits, such as `config` or `memory-entry`. It names the folder of the format's fixtures,
    /// `tests/fixtures/<name>/`, in the crate that writes the format.
    pub name: &'static str,
    /// The package name of the workspace crate that writes the format and holds its fixtures.
    pub owner: &'static str,
    /// How a file of the format records its version.
    pub marker: Marker,
    /// The version this build writes. Versions start at 1.
    pub current: u32,
}

/// How a file records its version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Marker {
    /// A JSON `format` field that holds this prefix followed by the version. The prefix is
    /// `shellcraft-<name>-`, so version 2 of the format `state` is `shellcraft-state-2`.
    Tag(&'static str),
    /// A top-level TOML key that holds the version as an integer, such as `schema_version`.
    Key(&'static str),
    /// A binary header that starts with these bytes and then holds the version.
    Magic(&'static [u8]),
    /// SQLite's `PRAGMA user_version`.
    UserVersion,
    /// A table of a SQLite database, with this name, whose one row holds the version in its
    /// `version` column.
    VersionTable(&'static str),
}
