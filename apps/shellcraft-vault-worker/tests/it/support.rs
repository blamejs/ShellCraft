//! SQLite in memory as a vault's database, vault entries built from their layout, devices that sign
//! requests, a store that yields before each call, and a poller for futures.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::{Pin, pin};
use std::task::{Context, Poll, Waker};

use craft_vault_relay::{
    AppendBatch, Clock, Commit, CounterStamp, DeviceId, DeviceRecord, Environment, ItemId, LogHead, RelayStore, Request, Route, StoreError, VaultId,
    VaultState, Verifier, body_hash, sign,
};
use ed25519_dalek::{Signer, SigningKey};
use rusqlite::Connection;
use rusqlite::types::{Value as SqlValue, ValueRef};
use shellcraft_vault_worker::db::{Database, MAX_INTEGER, Param, Value};
use shellcraft_vault_worker::entry::{
    BODY_HASH_CONTEXT, ENTRY_HASH_CONTEXT, FORMAT_VERSION, KIND_DEVICE_ADD, KIND_ITEM, KIND_RECOVERY_KEY, SIGNATURE_CONTEXT,
};
use shellcraft_vault_worker::schema;
use shellcraft_vault_worker::store::SqlStore;

pub const HOST: &str = "vault.example";
pub const START: u64 = 1_800_000_000;

/// SQLite in memory, with the Durable Object storage's bound on integers, and a statement that
/// can be made to fail.
pub struct Sqlite {
    conn: Connection,
    fail_on: RefCell<Option<&'static str>>,
}

impl Sqlite {
    /// An empty database.
    pub fn new() -> Self {
        Self { conn: Connection::open_in_memory().unwrap(), fail_on: RefCell::new(None) }
    }

    /// An empty database brought to the current schema.
    pub fn migrated() -> Self {
        let db = Self::new();
        schema::migrate(&db).unwrap();
        db
    }

    /// Makes every later statement that contains `text` fail.
    pub fn fail_on(&self, text: &'static str) {
        *self.fail_on.borrow_mut() = Some(text);
    }

    /// The number of rows of `table`.
    pub fn count(&self, table: &str) -> i64 {
        self.conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0)).unwrap()
    }

    /// The names of the tables.
    pub fn tables(&self) -> Vec<String> {
        let mut stmt = self.conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name").unwrap();
        stmt.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
    }

    /// The statement that makes each table, by table name.
    pub fn schema(&self) -> Vec<(String, String)> {
        let mut stmt = self.conn.prepare("SELECT name, sql FROM sqlite_master WHERE type = 'table' ORDER BY name").unwrap();
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().map(Result::unwrap).collect()
    }

    /// Runs `sql` directly.
    pub fn execute(&self, sql: &str) {
        self.conn.execute_batch(sql).unwrap();
    }
}

impl Database for Sqlite {
    fn query(&self, sql: &str, params: &[Param<'_>]) -> Result<Vec<Vec<Value>>, StoreError> {
        if self.fail_on.borrow().is_some_and(|text| sql.contains(text)) {
            return Err(StoreError);
        }
        let params = params
            .iter()
            .map(|param| match param {
                Param::Integer(n) if (0..=MAX_INTEGER).contains(n) => Ok(SqlValue::Integer(*n)),
                Param::Integer(_) => Err(StoreError),
                Param::Blob(bytes) => Ok(SqlValue::Blob(bytes.to_vec())),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut stmt = self.conn.prepare(sql).map_err(|_| StoreError)?;
        let columns = stmt.column_count();
        let mut rows = stmt.query(rusqlite::params_from_iter(params)).map_err(|_| StoreError)?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(|_| StoreError)? {
            let values = (0..columns)
                .map(|i| match row.get_ref(i).map_err(|_| StoreError)? {
                    ValueRef::Null => Ok(Value::Null),
                    ValueRef::Integer(n) => Ok(Value::Integer(n)),
                    ValueRef::Blob(bytes) => Ok(Value::Blob(bytes.to_vec())),
                    _ => Err(StoreError),
                })
                .collect::<Result<Vec<_>, _>>()?;
            out.push(values);
        }
        Ok(out)
    }

    fn transaction<T>(&self, op: impl FnOnce() -> Result<T, StoreError>) -> Result<T, StoreError> {
        self.conn.execute_batch("BEGIN").map_err(|_| StoreError)?;
        let result = op();
        let end = if result.is_ok() { "COMMIT" } else { "ROLLBACK" };
        self.conn.execute_batch(end).map_err(|_| StoreError)?;
        result
    }
}

/// A vault entry, format version 1, built from its layout and signed with `key`.
pub fn entry(vault: VaultId, head: LogHead, device: DeviceId, key: &SigningKey, kind: u16, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&FORMAT_VERSION.to_be_bytes());
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(vault.as_bytes());
    out.extend_from_slice(&head.len.to_be_bytes());
    out.extend_from_slice(&head.hash);
    out.extend_from_slice(device.as_bytes());
    out.extend_from_slice(&1_000u64.to_be_bytes());
    if matches!(kind, KIND_DEVICE_ADD | KIND_RECOVERY_KEY) {
        out.extend_from_slice(&[0; 56]);
    } else {
        out.extend_from_slice(&[0x42; 16]);
        out.extend_from_slice(&3u64.to_be_bytes());
        out.extend_from_slice(&[0x24; 32]);
    }
    out.extend_from_slice(&blake3::derive_key(BODY_HASH_CONTEXT, body));
    out.extend_from_slice(&u32::try_from(body.len()).unwrap().to_be_bytes());
    assert_eq!(out.len(), 176);
    let signature = key.sign(&[SIGNATURE_CONTEXT, &out].concat()).to_bytes();
    out.extend_from_slice(&signature);
    out.extend_from_slice(body);
    out
}

/// The hash of `entry`: over its header and signature.
pub fn hash(entry: &[u8]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_derive_key(ENTRY_HASH_CONTEXT);
    hasher.update(&entry[..240]);
    *hasher.finalize().as_bytes()
}

/// The head after `entry`, which follows `head`.
pub fn after(head: LogHead, entry: &[u8]) -> LogHead {
    LogHead { len: head.len + 1, hash: hash(entry) }
}

/// The head before a vault's first entry.
pub const EMPTY: LogHead = LogHead { len: 0, hash: [0; 32] };

/// A device with its key and the counter of its last request.
pub struct Device {
    pub id: DeviceId,
    pub key: SigningKey,
    counter: Cell<u64>,
}

impl Device {
    pub fn new(seed: u8) -> Self {
        Self { id: DeviceId::from_bytes([seed; 16]), key: SigningKey::from_bytes(&[seed; 32]), counter: Cell::new(0) }
    }

    /// A device-add entry of `added`, signed by this device after `head`.
    pub fn enroll(&self, vault: VaultId, head: LogHead, added: &Device) -> Vec<u8> {
        let wrap = craft_vault::WrapSecretKey::from_seed(&added.key.to_bytes());
        let draft =
            craft_vault::EntryDraft::device_add(craft_vault::DeviceId(*added.id.as_bytes()), &added.key.verifying_key(), wrap.public_key(), 0);
        self.client_entry(vault, head, &draft)
    }

    pub fn client_entry(&self, vault: VaultId, head: LogHead, draft: &craft_vault::EntryDraft) -> Vec<u8> {
        craft_vault::Entry::sign(
            craft_vault::VaultId(*vault.as_bytes()),
            head.len,
            craft_vault::EntryHash(head.hash),
            craft_vault::DeviceId(*self.id.as_bytes()),
            &self.key,
            draft,
        )
        .to_bytes()
    }

    /// An item entry with `body`, signed by this device after `head`.
    pub fn item(&self, vault: VaultId, head: LogHead, body: &[u8]) -> Vec<u8> {
        entry(vault, head, self.id, &self.key, KIND_ITEM, body)
    }

    /// The authorization header of the device's next request.
    pub fn sign(&self, route: &Route, body: &[u8]) -> String {
        self.counter.set(self.counter.get() + 1);
        self.sign_with(route, body, self.counter.get())
    }

    /// The authorization header of a request with `counter`.
    pub fn sign_with(&self, route: &Route, body: &[u8], counter: u64) -> String {
        let request = Request { environment: Environment::Staging, host: HOST, route, body_hash: body_hash(body) };
        sign(&self.key, self.id, &request, START, counter).unwrap().header_value()
    }

    /// The record of this device as first enrolled.
    pub fn record(&self) -> DeviceRecord {
        DeviceRecord { device: self.id, key: self.key.verifying_key().to_bytes(), last_counter: 0 }
    }
}

pub fn verifier() -> Verifier {
    Verifier::new(Environment::Staging, HOST).unwrap()
}

/// A clock at [`START`].
pub struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> u64 {
        START
    }
}

/// A future that is pending once before it is ready.
struct YieldOnce(bool);

impl Future for YieldOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            Poll::Pending
        }
    }
}

/// A store that is pending once before each call, so that another request can run between any
/// two of a request's store calls.
pub struct Yielding<S>(pub S);

impl<S: RelayStore> RelayStore for Yielding<S> {
    async fn create(&self, vault: VaultId, genesis: &[u8], head: LogHead, device: DeviceRecord) -> Result<bool, StoreError> {
        YieldOnce(false).await;
        self.0.create(vault, genesis, head, device).await
    }

    async fn state(&self, vault: VaultId) -> Result<Option<VaultState>, StoreError> {
        YieldOnce(false).await;
        self.0.state(vault).await
    }

    async fn append(&self, vault: VaultId, batch: &AppendBatch<'_>) -> Result<Commit, StoreError> {
        YieldOnce(false).await;
        self.0.append(vault, batch).await
    }

    async fn stamp(&self, vault: VaultId, counter: CounterStamp) -> Result<Commit, StoreError> {
        YieldOnce(false).await;
        self.0.stamp(vault, counter).await
    }

    async fn entries(&self, vault: VaultId, from: u64, max_entries: usize, max_bytes: usize) -> Result<Vec<Vec<u8>>, StoreError> {
        YieldOnce(false).await;
        self.0.entries(vault, from, max_entries, max_bytes).await
    }

    async fn put_head(&self, vault: VaultId, counter: CounterStamp, head: &[u8]) -> Result<Commit, StoreError> {
        YieldOnce(false).await;
        self.0.put_head(vault, counter, head).await
    }

    async fn heads(&self, vault: VaultId) -> Result<Vec<(DeviceId, Vec<u8>)>, StoreError> {
        YieldOnce(false).await;
        self.0.heads(vault).await
    }

    async fn put_wraps(&self, vault: VaultId, item: ItemId, counter: CounterStamp, wraps: &[u8]) -> Result<Commit, StoreError> {
        YieldOnce(false).await;
        self.0.put_wraps(vault, item, counter, wraps).await
    }

    async fn wraps(&self, vault: VaultId, item: ItemId) -> Result<Option<Vec<u8>>, StoreError> {
        YieldOnce(false).await;
        self.0.wraps(vault, item).await
    }
}

/// Polls `future` once.
pub fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

/// Runs `future` to its end.
pub fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(output) = poll(future.as_mut()) {
            return output;
        }
    }
}

/// Runs two futures to their ends, polling them in turn, so each runs one step between the
/// other's steps.
pub fn race<A: Future, B: Future>(a: A, b: B) -> (A::Output, B::Output) {
    let (mut a, mut b) = (pin!(a), pin!(b));
    let (mut out_a, mut out_b) = (None, None);
    while out_a.is_none() || out_b.is_none() {
        if out_a.is_none()
            && let Poll::Ready(v) = poll(a.as_mut())
        {
            out_a = Some(v);
        }
        if out_b.is_none()
            && let Poll::Ready(v) = poll(b.as_mut())
        {
            out_b = Some(v);
        }
    }
    (out_a.unwrap(), out_b.unwrap())
}

/// A store on a migrated database.
pub fn store() -> SqlStore<Sqlite> {
    SqlStore::new(Sqlite::migrated())
}
