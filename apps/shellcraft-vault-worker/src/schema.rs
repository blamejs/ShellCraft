//! The tables of a vault's database and the migrations that make them.
//!
//! Each vault has its own database. `schema_version` holds the number of migrations applied to
//! it. [`migrate`] applies the ones after that number in one transaction, and leaves a database
//! that a newer service version migrated further alone, so that a rolled-back service does not
//! write to tables it does not know. [`status`] reads the schema without writing, so a request
//! to a vault that was never created leaves its database empty.
//!
//! The database is the format `vault-database` in the `shellcraft-formats` registry. The Worker does
//! not link that crate, so a test compares the table and the number of [`MIGRATIONS`] with the row,
//! and another opens a database of each version from `tests/fixtures/vault-database/`.
//!
//! | Table | Columns |
//! |-------|---------|
//! | `vault` | one row: the vault id, and the log head's length and hash |
//! | `entries` | each entry's position, counted from 0, and its bytes |
//! | `devices` | each enrolled device in enrollment order: its id, its Ed25519 public key, and the counter of its last accepted request as an 8-byte big-endian blob |
//! | `heads` | each device's latest signed head |
//! | `wraps` | each item's key wraps |

use std::cmp::Ordering;
use std::fmt;

use craft_vault_relay::StoreError;

use crate::db::{Database, Param};

/// The migrations, in order. Each is a list of statements. A new migration is added at the end,
/// with the version in the `shellcraft-formats` row raised by one and a fixture of the new version;
/// a migration that has been deployed is never changed.
pub const MIGRATIONS: &[&[&str]] = &[&[
    "CREATE TABLE vault (id INTEGER PRIMARY KEY CHECK (id = 0), vault BLOB NOT NULL, head_len INTEGER NOT NULL, head_hash BLOB NOT NULL)",
    "CREATE TABLE entries (position INTEGER PRIMARY KEY, entry BLOB NOT NULL)",
    "CREATE TABLE devices (ord INTEGER PRIMARY KEY, device BLOB NOT NULL UNIQUE, key BLOB NOT NULL UNIQUE, last_counter BLOB NOT NULL)",
    "CREATE TABLE heads (device BLOB PRIMARY KEY, head BLOB NOT NULL)",
    "CREATE TABLE wraps (item BLOB PRIMARY KEY, wraps BLOB NOT NULL)",
]];

const VERSION_TABLE: &str = "CREATE TABLE IF NOT EXISTS schema_version (id INTEGER PRIMARY KEY CHECK (id = 0), version INTEGER NOT NULL)";

/// Why a vault's database could not be brought to the current schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchemaError {
    /// A newer service version applied more migrations than this one knows.
    Newer {
        /// The number of migrations applied to the database.
        found: i64,
    },
    /// A statement failed, and none of the migration's changes were kept.
    Store(StoreError),
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SchemaError::Newer { found } => {
                write!(f, "the vault's database has {found} migrations applied, and this service knows {}", MIGRATIONS.len())
            }
            SchemaError::Store(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SchemaError {}

impl From<StoreError> for SchemaError {
    fn from(error: StoreError) -> Self {
        SchemaError::Store(error)
    }
}

/// The schema of a vault's database, as [`status`] reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// The database has none of the service's tables: no vault was created on it.
    Absent,
    /// Some migrations are not applied yet.
    Older,
    /// Every migration is applied.
    Current,
}

/// Reads the schema of `db` without writing to it.
pub fn status(db: &impl Database) -> Result<Status, SchemaError> {
    if db.query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_version'", &[])?.is_empty() {
        return Ok(Status::Absent);
    }
    let found = version(db)?;
    match usize::try_from(found).ok().map(|done| done.cmp(&MIGRATIONS.len())) {
        Some(Ordering::Less) => Ok(Status::Older),
        Some(Ordering::Equal) => Ok(Status::Current),
        _ => Err(SchemaError::Newer { found }),
    }
}

/// Applies the migrations `db` does not have yet, in one transaction. Returns how many it
/// applied.
pub fn migrate(db: &impl Database) -> Result<usize, SchemaError> {
    db.transaction(|| apply(db))?
}

/// Applies the migrations `db` does not have yet, in the caller's transaction. An outer error
/// undoes the transaction; an inner one is a database that a newer service migrated, to which
/// nothing was written.
pub(crate) fn apply(db: &impl Database) -> Result<Result<usize, SchemaError>, StoreError> {
    db.query(VERSION_TABLE, &[])?;
    let found = version(db)?;
    let Some(pending) = usize::try_from(found).ok().and_then(|done| MIGRATIONS.get(done..)) else {
        return Ok(Err(SchemaError::Newer { found }));
    };
    for statement in pending.iter().flat_map(|migration| migration.iter()) {
        db.query(statement, &[])?;
    }
    if !pending.is_empty() {
        let version = i64::try_from(MIGRATIONS.len()).map_err(|_| StoreError)?;
        db.query(
            "INSERT INTO schema_version (id, version) VALUES (0, ?) ON CONFLICT (id) DO UPDATE SET version = excluded.version",
            &[Param::Integer(version)],
        )?;
    }
    Ok(Ok(pending.len()))
}

/// The number of migrations applied to `db`, whose `schema_version` table exists.
fn version(db: &impl Database) -> Result<i64, StoreError> {
    match db.query("SELECT version FROM schema_version WHERE id = 0", &[])?.first() {
        None => Ok(0),
        Some(row) => row.first().ok_or(StoreError)?.integer(),
    }
}
