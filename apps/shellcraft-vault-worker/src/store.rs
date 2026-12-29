//! [`SqlStore`]: the relay's [`RelayStore`] on one vault's SQLite database.
//!
//! The database holds one vault, the one its Durable Object serves; a call that names another
//! vault finds none. Every call runs as one synchronous transaction ([`Database::transaction`]),
//! so its checks and its changes cannot interleave with another request's, and a call that
//! fails keeps none of its changes. The futures it returns are ready when they are made.
//!
//! An append runs the check of the request counter, the check of the expected head, the entry
//! rows, the enrolled devices, the head update and the counter update in one transaction. A
//! second append that read the same head before the first one committed finds the head moved
//! and changes nothing ([`Commit::NotHead`]), so the log stays one chain. A replay of the first
//! one finds its counter stored ([`Commit::Replayed`]).
//!
//! A store opened on a database with no schema ([`SqlStore::open`]) reads it as holding no vault
//! and does not write to it. Only [`RelayStore::create`] migrates it, in the transaction that
//! creates the vault, so a request to a vault that does not exist leaves no storage behind.
//!
//! Costs: an append is one transaction of 4 reads and 2 writes plus one write per entry and per
//! enrolled device. A read of entries is one transaction of two indexed range queries on the
//! entry positions: the first reads only the entries' lengths, and the second reads at most the
//! entries that fit in the page, so a page holds at most one entry beyond its byte bound in
//! memory.

use std::cell::Cell;
use std::future::{Future, ready};

use craft_vault_relay::{AppendBatch, Commit, CounterStamp, DeviceId, DeviceRecord, ItemId, LogHead, RelayStore, StoreError, VaultId, VaultState};

use crate::db::{Database, MAX_INTEGER, Param, Value};
use crate::schema::{self, SchemaError, Status};

/// A [`RelayStore`] on a vault's SQLite database.
#[derive(Debug)]
pub struct SqlStore<D> {
    db: D,
    /// Whether the database has the current schema. Without it, the database holds no vault.
    schema: Cell<bool>,
}

impl<D: Database> SqlStore<D> {
    /// The store on `db`, which [`schema::migrate`] has brought to the current schema.
    pub fn new(db: D) -> Self {
        Self { db, schema: Cell::new(true) }
    }

    /// The store on `db` as it is. A database with no schema is read as holding no vault, and
    /// nothing is written to it until a vault is created. A database with an older schema is
    /// migrated. A database that a newer service migrated is refused.
    pub fn open(db: D) -> Result<Self, SchemaError> {
        let schema = match schema::status(&db)? {
            Status::Absent => false,
            Status::Older => {
                schema::migrate(&db)?;
                true
            }
            Status::Current => true,
        };
        Ok(Self { db, schema: Cell::new(schema) })
    }

    /// Whether the database has the current schema.
    pub fn has_schema(&self) -> bool {
        self.schema.get()
    }

    /// The database.
    pub fn database(&self) -> &D {
        &self.db
    }

    /// The log head, or `None` when the database holds no vault or another vault than `vault`.
    fn head(&self, vault: VaultId) -> Result<Option<LogHead>, StoreError> {
        let rows = self.db.query("SELECT vault, head_len, head_hash FROM vault WHERE id = 0", &[])?;
        let Some([stored, len, hash]) = rows.first().map(Vec::as_slice) else {
            return Ok(None);
        };
        if stored.blob()? != vault.as_bytes() {
            return Ok(None);
        }
        let len = u64::try_from(len.integer()?).map_err(|_| StoreError)?;
        let hash = <[u8; 32]>::try_from(hash.blob()?).map_err(|_| StoreError)?;
        Ok(Some(LogHead { len, hash }))
    }

    /// The enrolled devices, in enrollment order.
    fn devices(&self) -> Result<Vec<DeviceRecord>, StoreError> {
        let rows = self.db.query("SELECT device, key, last_counter FROM devices ORDER BY ord", &[])?;
        rows.iter()
            .map(|row| match row.as_slice() {
                [device, key, counter] => Ok(DeviceRecord {
                    device: DeviceId::from_bytes(<[u8; 16]>::try_from(device.blob()?).map_err(|_| StoreError)?),
                    key: <[u8; 32]>::try_from(key.blob()?).map_err(|_| StoreError)?,
                    last_counter: read_counter(counter)?,
                }),
                _ => Err(StoreError),
            })
            .collect()
    }

    /// [`Commit::NoVault`] when the device is not enrolled, [`Commit::Replayed`] when its stored
    /// counter is not lower than the stamp's, otherwise `None`.
    fn refusal(&self, stamp: CounterStamp) -> Result<Option<Commit>, StoreError> {
        let rows = self.db.query("SELECT last_counter FROM devices WHERE device = ?", &[Param::Blob(stamp.device.as_bytes())])?;
        let Some(row) = rows.first() else {
            return Ok(Some(Commit::NoVault));
        };
        let last = read_counter(row.first().ok_or(StoreError)?)?;
        Ok((last >= stamp.counter).then_some(Commit::Replayed { last }))
    }

    /// Stores the stamp's counter as the device's last counter.
    fn store_counter(&self, stamp: CounterStamp) -> Result<(), StoreError> {
        let counter = stamp.counter.to_be_bytes();
        self.db.query("UPDATE devices SET last_counter = ? WHERE device = ?", &[Param::Blob(&counter), Param::Blob(stamp.device.as_bytes())])?;
        Ok(())
    }

    /// Runs `op` as one transaction, or returns `absent` without touching the database when it
    /// has no schema and so holds no vault.
    fn in_vault<T>(&self, absent: T, op: impl FnOnce() -> Result<T, StoreError>) -> Result<T, StoreError> {
        if !self.schema.get() {
            return Ok(absent);
        }
        self.db.transaction(op)
    }

    /// Runs `write` and stores the stamp's counter in one transaction, if the vault holds the
    /// device and the stamp's counter is higher than its stored one.
    fn change(&self, vault: VaultId, stamp: CounterStamp, write: impl FnOnce() -> Result<(), StoreError>) -> Result<Commit, StoreError> {
        self.in_vault(Commit::NoVault, || {
            if self.head(vault)?.is_none() {
                return Ok(Commit::NoVault);
            }
            if let Some(refused) = self.refusal(stamp)? {
                return Ok(refused);
            }
            write()?;
            self.store_counter(stamp)?;
            Ok(Commit::Done)
        })
    }

    fn create_now(&self, vault: VaultId, genesis: &[u8], head: LogHead, device: DeviceRecord) -> Result<bool, StoreError> {
        if head.len != 1 {
            return Err(StoreError);
        }
        let created = self.db.transaction(|| {
            // The schema is made in the transaction that creates the vault, so a create that
            // fails leaves the database as empty as it was.
            if !self.schema.get() && schema::apply(&self.db)?.is_err() {
                return Err(StoreError);
            }
            if !self.db.query("SELECT 1 FROM vault WHERE id = 0", &[])?.is_empty() {
                return Ok(false);
            }
            self.db.query(
                "INSERT INTO vault (id, vault, head_len, head_hash) VALUES (0, ?, 1, ?)",
                &[Param::Blob(vault.as_bytes()), Param::Blob(&head.hash)],
            )?;
            self.db.query("INSERT INTO entries (position, entry) VALUES (0, ?)", &[Param::Blob(genesis)])?;
            let counter = device.last_counter.to_be_bytes();
            self.db.query(
                "INSERT INTO devices (ord, device, key, last_counter) VALUES (0, ?, ?, ?)",
                &[Param::Blob(device.device.as_bytes()), Param::Blob(&device.key), Param::Blob(&counter)],
            )?;
            Ok(true)
        })?;
        self.schema.set(true);
        Ok(created)
    }

    fn append_now(&self, vault: VaultId, batch: &AppendBatch<'_>) -> Result<Commit, StoreError> {
        let start = batch.expected.len;
        let count = u64::try_from(batch.entries.len()).map_err(|_| StoreError)?;
        if start.checked_add(count) != Some(batch.head.len) || integer(batch.head.len).is_err() {
            return Err(StoreError);
        }
        self.in_vault(Commit::NoVault, || {
            let Some(head) = self.head(vault)? else {
                return Ok(Commit::NoVault);
            };
            // The counter comes first: a replay of an append that moved the head is a replay, not
            // an append after a stale head.
            if let Some(refused) = self.refusal(batch.counter)? {
                return Ok(refused);
            }
            if head != batch.expected {
                return Ok(Commit::NotHead(head));
            }
            for (position, entry) in (start..).zip(&batch.entries) {
                self.db.query("INSERT INTO entries (position, entry) VALUES (?, ?)", &[Param::Integer(integer(position)?), Param::Blob(entry)])?;
            }
            for (device, key) in &batch.added {
                self.db.query(
                    "INSERT INTO devices (ord, device, key, last_counter) VALUES ((SELECT COALESCE(MAX(ord), -1) + 1 FROM devices), ?, ?, ?)",
                    &[Param::Blob(device.as_bytes()), Param::Blob(key), Param::Blob(&0u64.to_be_bytes())],
                )?;
            }
            self.db.query(
                "UPDATE vault SET head_len = ?, head_hash = ? WHERE id = 0",
                &[Param::Integer(integer(batch.head.len)?), Param::Blob(&batch.head.hash)],
            )?;
            self.store_counter(batch.counter)?;
            Ok(Commit::Done)
        })
    }

    fn entries_now(&self, vault: VaultId, from: u64, max_entries: usize, max_bytes: usize) -> Result<Vec<Vec<u8>>, StoreError> {
        let (Ok(from), Ok(limit)) = (integer(from), i64::try_from(max_entries)) else {
            return Ok(Vec::new());
        };
        self.in_vault(Vec::new(), || {
            if self.head(vault)?.is_none() || limit == 0 {
                return Ok(Vec::new());
            }
            let lengths = self.db.query(
                "SELECT length(entry) FROM entries WHERE position >= ? ORDER BY position LIMIT ?",
                &[Param::Integer(from), Param::Integer(limit)],
            )?;
            let mut total = 0usize;
            let mut fit = 0i64;
            for row in &lengths {
                let len = usize::try_from(row.first().ok_or(StoreError)?.integer()?).map_err(|_| StoreError)?;
                total = total.saturating_add(len);
                if total > max_bytes && fit > 0 {
                    break;
                }
                fit += 1;
            }
            if fit == 0 {
                return Ok(Vec::new());
            }
            let rows = self
                .db
                .query("SELECT entry FROM entries WHERE position >= ? ORDER BY position LIMIT ?", &[Param::Integer(from), Param::Integer(fit)])?;
            rows.into_iter().map(|row| row.into_iter().next().ok_or(StoreError)?.into_blob()).collect()
        })
    }

    fn state_now(&self, vault: VaultId) -> Result<Option<VaultState>, StoreError> {
        self.in_vault(None, || {
            let Some(head) = self.head(vault)? else {
                return Ok(None);
            };
            Ok(Some(VaultState { head, devices: self.devices()? }))
        })
    }

    fn heads_now(&self, vault: VaultId) -> Result<Vec<(DeviceId, Vec<u8>)>, StoreError> {
        self.in_vault(Vec::new(), || {
            if self.head(vault)?.is_none() {
                return Ok(Vec::new());
            }
            let rows = self.db.query("SELECT device, head FROM heads ORDER BY device", &[])?;
            rows.into_iter()
                .map(|row| {
                    let mut row = row.into_iter();
                    let (Some(device), Some(head), None) = (row.next(), row.next(), row.next()) else {
                        return Err(StoreError);
                    };
                    let device = DeviceId::from_bytes(<[u8; 16]>::try_from(device.blob()?).map_err(|_| StoreError)?);
                    Ok((device, head.into_blob()?))
                })
                .collect()
        })
    }

    fn wraps_now(&self, vault: VaultId, item: ItemId) -> Result<Option<Vec<u8>>, StoreError> {
        self.in_vault(None, || {
            if self.head(vault)?.is_none() {
                return Ok(None);
            }
            let rows = self.db.query("SELECT wraps FROM wraps WHERE item = ?", &[Param::Blob(item.as_bytes())])?;
            rows.into_iter().next().map(|row| row.into_iter().next().ok_or(StoreError)?.into_blob()).transpose()
        })
    }
}

impl<D: Database> RelayStore for SqlStore<D> {
    fn create(&self, vault: VaultId, genesis: &[u8], head: LogHead, device: DeviceRecord) -> impl Future<Output = Result<bool, StoreError>> {
        ready(self.create_now(vault, genesis, head, device))
    }

    fn state(&self, vault: VaultId) -> impl Future<Output = Result<Option<VaultState>, StoreError>> {
        ready(self.state_now(vault))
    }

    fn append(&self, vault: VaultId, batch: &AppendBatch<'_>) -> impl Future<Output = Result<Commit, StoreError>> {
        ready(self.append_now(vault, batch))
    }

    fn stamp(&self, vault: VaultId, counter: CounterStamp) -> impl Future<Output = Result<Commit, StoreError>> {
        ready(self.change(vault, counter, || Ok(())))
    }

    fn entries(&self, vault: VaultId, from: u64, max_entries: usize, max_bytes: usize) -> impl Future<Output = Result<Vec<Vec<u8>>, StoreError>> {
        ready(self.entries_now(vault, from, max_entries, max_bytes))
    }

    fn put_head(&self, vault: VaultId, counter: CounterStamp, head: &[u8]) -> impl Future<Output = Result<Commit, StoreError>> {
        ready(self.change(vault, counter, || {
            self.db.query(
                "INSERT INTO heads (device, head) VALUES (?, ?) ON CONFLICT (device) DO UPDATE SET head = excluded.head",
                &[Param::Blob(counter.device.as_bytes()), Param::Blob(head)],
            )?;
            Ok(())
        }))
    }

    fn heads(&self, vault: VaultId) -> impl Future<Output = Result<Vec<(DeviceId, Vec<u8>)>, StoreError>> {
        ready(self.heads_now(vault))
    }

    fn put_wraps(&self, vault: VaultId, item: ItemId, counter: CounterStamp, wraps: &[u8]) -> impl Future<Output = Result<Commit, StoreError>> {
        ready(self.change(vault, counter, || {
            self.db.query(
                "INSERT INTO wraps (item, wraps) VALUES (?, ?) ON CONFLICT (item) DO UPDATE SET wraps = excluded.wraps",
                &[Param::Blob(item.as_bytes()), Param::Blob(wraps)],
            )?;
            Ok(())
        }))
    }

    fn wraps(&self, vault: VaultId, item: ItemId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> {
        ready(self.wraps_now(vault, item))
    }
}

/// A position or a log length as a stored integer, at most [`MAX_INTEGER`].
fn integer(n: u64) -> Result<i64, StoreError> {
    i64::try_from(n).ok().filter(|n| *n <= MAX_INTEGER).ok_or(StoreError)
}

/// A counter stored as an 8-byte big-endian blob.
fn read_counter(value: &Value) -> Result<u64, StoreError> {
    <[u8; 8]>::try_from(value.blob()?).map(u64::from_be_bytes).map_err(|_| StoreError)
}
