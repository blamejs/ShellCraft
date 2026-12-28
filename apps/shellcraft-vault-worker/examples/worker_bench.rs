//! Prints the time per operation of the Worker's own code, run natively with SQLite in memory in
//! place of the Durable Object's storage: the front Worker's checks, reading and checking one
//! vault entry, and the relay's append of one entry and read of a full page on the SQLite store.
//!
//! Run with `cargo run --release -p shellcraft-vault-worker --example worker_bench`.

use std::future::Future;
use std::hint::black_box;
use std::pin::pin;
use std::task::{Context, Poll, Waker};
use std::time::Instant;

use craft_vault_relay::{
    Clock, DeviceId, Endpoint, EntryFormat, Environment, LogHead, Relay, Request, Route, StoreError, VaultId, Verifier, body_hash, frame, sign,
};
use ed25519_dalek::{Signer, SigningKey};
use rusqlite::Connection;
use rusqlite::types::{Value as SqlValue, ValueRef};
use shellcraft_vault_worker::db::{Database, Param, Value};
use shellcraft_vault_worker::entry::{BODY_HASH_CONTEXT, ENTRY_HASH_CONTEXT, KIND_ITEM, SIGNATURE_CONTEXT, VaultEntries};
use shellcraft_vault_worker::front::admit;
use shellcraft_vault_worker::schema::migrate;
use shellcraft_vault_worker::store::SqlStore;

const NOW: u64 = 1_800_000_000;
const HOST: &str = "vault.example";
const VAULT: VaultId = VaultId::from_bytes([0xa7; 16]);
const BODY: usize = 4096;

struct Sqlite(Connection);

impl Database for Sqlite {
    fn query(&self, sql: &str, params: &[Param<'_>]) -> Result<Vec<Vec<Value>>, StoreError> {
        let params: Vec<SqlValue> = params
            .iter()
            .map(|p| match p {
                Param::Integer(n) => SqlValue::Integer(*n),
                Param::Blob(b) => SqlValue::Blob(b.to_vec()),
            })
            .collect();
        let mut stmt = self.0.prepare_cached(sql).map_err(|_| StoreError)?;
        let columns = stmt.column_count();
        let mut rows = stmt.query(rusqlite::params_from_iter(params)).map_err(|_| StoreError)?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(|_| StoreError)? {
            let mut values = Vec::with_capacity(columns);
            for i in 0..columns {
                values.push(match row.get_ref(i).map_err(|_| StoreError)? {
                    ValueRef::Integer(n) => Value::Integer(n),
                    ValueRef::Blob(b) => Value::Blob(b.to_vec()),
                    _ => Value::Null,
                });
            }
            out.push(values);
        }
        Ok(out)
    }

    fn transaction<T>(&self, op: impl FnOnce() -> Result<T, StoreError>) -> Result<T, StoreError> {
        self.0.execute_batch("BEGIN").map_err(|_| StoreError)?;
        let result = op();
        self.0.execute_batch(if result.is_ok() { "COMMIT" } else { "ROLLBACK" }).map_err(|_| StoreError)?;
        result
    }
}

struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> u64 {
        NOW
    }
}

fn entry(head: LogHead, device: DeviceId, key: &SigningKey, kind: u16, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(240 + body.len());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(VAULT.as_bytes());
    out.extend_from_slice(&head.len.to_be_bytes());
    out.extend_from_slice(&head.hash);
    out.extend_from_slice(device.as_bytes());
    out.extend_from_slice(&[0; 8 + 16 + 8 + 32]);
    out.extend_from_slice(&blake3::derive_key(BODY_HASH_CONTEXT, body));
    out.extend_from_slice(&u32::try_from(body.len()).unwrap_or(u32::MAX).to_be_bytes());
    let signature = key.sign(&[SIGNATURE_CONTEXT, &out].concat()).to_bytes();
    out.extend_from_slice(&signature);
    out.extend_from_slice(body);
    out
}

fn after(head: LogHead, entry: &[u8]) -> LogHead {
    let mut hasher = blake3::Hasher::new_derive_key(ENTRY_HASH_CONTEXT);
    hasher.update(&entry[..240]);
    LogHead { len: head.len + 1, hash: *hasher.finalize().as_bytes() }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            return output;
        }
    }
}

fn time(label: &str, runs: u32, mut op: impl FnMut()) {
    let start = Instant::now();
    for _ in 0..runs {
        op();
    }
    println!("{label}: {:?} per operation", start.elapsed() / runs);
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = "/v1/vaults/a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7/entries";
    time("front checks", 100_000, || {
        let _ = black_box(admit("POST", black_box(path), false, Some("4336")));
    });

    let key = SigningKey::from_bytes(&[7; 32]);
    let device = DeviceId::from_bytes([1; 16]);
    let public = key.verifying_key();
    let id = craft_vault::DeviceId(*device.as_bytes());
    let wrap = craft_vault::WrapSecretKey::from_seed(&key.to_bytes());
    let draft = craft_vault::EntryDraft::device_add(id, &public, wrap.public_key(), 0);
    let genesis = craft_vault::Entry::sign(craft_vault::VaultId(*VAULT.as_bytes()), 0, craft_vault::EntryHash::ZERO, id, &key, &draft).to_bytes();
    let sample = entry(after(LogHead { len: 0, hash: [0; 32] }, &genesis), device, &key, KIND_ITEM, &[5; BODY]);
    time("read and check one 4 KiB entry", 2_000, || {
        let _ = black_box(VaultEntries.read(black_box(&sample)));
        let _ = black_box(VaultEntries.signed_by(&sample, &public));
    });

    let db = Sqlite(Connection::open_in_memory()?);
    migrate(&db).map_err(|e| e.to_string())?;
    let verifier = Verifier::new(Environment::Staging, HOST).map_err(|e| e.to_string())?;
    let relay = Relay::new(SqlStore::new(&db), FixedClock, VaultEntries, verifier);
    let mut head = block_on(relay.create(VAULT, &genesis)).map_err(|e| e.to_string())?;
    let append = Route::new(VAULT, Endpoint::Append);
    let mut counter = 0;
    let runs = 2_000;
    let start = Instant::now();
    for n in 0..runs {
        let item = entry(head, device, &key, KIND_ITEM, &[n as u8; BODY]);
        let body = frame::join([&item[..]]);
        counter += 1;
        let request = Request { environment: Environment::Staging, host: HOST, route: &append, body_hash: body_hash(&body) };
        let header = sign(&key, device, &request, NOW, counter).map_err(|e| e.to_string())?.header_value();
        block_on(relay.handle(&append, &header, &body)).map_err(|e| e.to_string())?;
        head = after(head, &item);
    }
    println!("append, 1 entry of 4 KiB, signing included: {:?} per request", start.elapsed() / runs);

    let read = Route::new(VAULT, Endpoint::Read { after: 1 });
    time("read, one page (1 MiB)", 200, || {
        counter += 1;
        let request = Request { environment: Environment::Staging, host: HOST, route: &read, body_hash: body_hash(b"") };
        if let Ok(auth) = sign(&key, device, &request, NOW, counter) {
            let _ = black_box(block_on(relay.handle(&read, &auth.header_value(), b"")));
        }
    });
    Ok(())
}
