//! The Worker's entry points: the front Worker's `fetch` handler and the vault Durable Object.
//!
//! The front Worker runs [`front::admit`] and sends a request that passes to the Durable Object
//! named by the vault id, through the `VAULTS` binding. The Durable Object admits at most
//! [`gate::MAX_WAITING`] requests at once, opens its database with [`SqlStore::open`], which
//! migrates a database with an older schema and writes nothing to one with no schema, reads the
//! body up to [`MAX_BODY_LEN`], and has the relay check and carry out the request on its SQLite
//! storage.

use std::cell::Cell;

#[cfg(feature = "runtime-testing")]
use craft_vault_relay::VaultId;
use craft_vault_relay::auth::MAX_BODY_LEN;
use craft_vault_relay::{Clock, Method, Relay, Reply, Route, StoreError, Verifier};
use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsCast, JsValue};
use worker::{Context, DurableObject, Env, Request, Response, Result, SqlStorage, SqlStorageValue, State, console_error, durable_object, event};

use crate::body::{self, BodyError};
use crate::config::{self, ENVIRONMENT_VAR, HOST_VAR, VAULTS_BINDING};
use crate::db::{Database, Param, Value};
use crate::entry::VaultEntries;
use crate::front::{self, route_status};
use crate::gate::{self, Gate, RETRY_AFTER_SECS};
use crate::store::SqlStore;
#[cfg(feature = "runtime-testing")]
use crate::testing::{self, Probe, ROLLBACK_TABLE};

#[wasm_bindgen]
extern "C" {
    /// The Durable Object's storage, for its `transactionSync` method, which `worker` does not
    /// bind.
    type TransactionStorage;

    /// Runs `op` as one synchronous transaction, which is undone when `op` throws.
    #[wasm_bindgen(method, catch, js_name = transactionSync)]
    fn transaction_sync(this: &TransactionStorage, op: &mut dyn FnMut() -> JsResult<()>) -> JsResult<JsValue>;
}

/// A result whose error is a thrown JavaScript value.
type JsResult<T> = std::result::Result<T, JsValue>;

/// The export that marks a build with the test routes. It does nothing. `cargo xtask worker-modules`
/// refuses modules that hold its name (`TEST_NAMES` in `xtask/src/worker_runtime.rs`).
#[cfg(feature = "runtime-testing")]
#[wasm_bindgen]
pub fn runtime_testing_build() {}

/// The front Worker.
#[event(fetch)]
pub async fn fetch(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    let url = req.url()?;
    let length = req.headers().get("content-length")?;
    #[cfg(feature = "runtime-testing")]
    if let Some((vault, _)) = testing::parse(req.method().as_ref(), url.path()) {
        let stub = env.durable_object(VAULTS_BINDING)?.id_from_name(&vault.to_string())?.get_stub()?;
        return stub.fetch_with_request(req).await;
    }
    let route = match front::admit(req.method().as_ref(), url.path(), url.query().is_some(), length.as_deref()) {
        Ok(route) => route,
        Err(refusal) => return text(refusal.status, &refusal.message),
    };
    let stub = env.durable_object(VAULTS_BINDING)?.id_from_name(&route.vault.to_string())?.get_stub()?;
    stub.fetch_with_request(req).await
}

/// One vault's Durable Object.
#[durable_object]
pub struct VaultObject {
    database: DoDatabase,
    verifier: Option<Verifier>,
    gate: Gate,
    migrated: Cell<bool>,
}

impl DurableObject for VaultObject {
    fn new(state: State, env: Env) -> Self {
        let setting = |name: &str| env.var(name).map(|v| v.to_string()).ok();
        let verifier = setting(ENVIRONMENT_VAR).zip(setting(HOST_VAR)).and_then(|(environment, host)| config::verifier(&environment, &host));
        let storage = state.storage();
        let database = DoDatabase { sql: storage.sql(), transactions: state.as_raw().storage().map(|s| JsValue::from(s).unchecked_into()).ok() };
        Self { database, verifier, gate: Gate::new(), migrated: Cell::new(false) }
    }

    async fn fetch(&self, mut req: Request) -> Result<Response> {
        let Some(_pass) = self.gate.enter() else {
            let mut response = text(429, &format!("the vault is serving {} requests; try again", gate::MAX_WAITING))?;
            response.headers_mut().set("retry-after", &RETRY_AFTER_SECS.to_string())?;
            return Ok(response);
        };
        let Some(verifier) = self.verifier.clone() else {
            return text(503, "the service is not configured");
        };
        let store = if self.migrated.get() {
            SqlStore::new(&self.database)
        } else {
            match SqlStore::open(&self.database) {
                Ok(store) => {
                    self.migrated.set(store.has_schema());
                    store
                }
                Err(error) => {
                    // No signature is checked yet, so the reason goes to the log and not to the caller.
                    console_error!("{error}");
                    return text(503, "the vault's database could not be opened");
                }
            }
        };
        let url = req.url()?;
        #[cfg(feature = "runtime-testing")]
        if let Some((vault, probe)) = testing::parse(req.method().as_ref(), url.path()) {
            return self.probe(store, verifier, vault, probe, &mut req).await;
        }
        let Some(method) = Method::parse(req.method().as_ref()) else {
            return text(405, "the service takes GET, PUT and POST");
        };
        let route = match Route::parse(method, url.path()) {
            Ok(route) => route,
            Err(error) => return text(route_status(error), &error.to_string()),
        };
        let authorization = req.headers().get("authorization")?.unwrap_or_default();
        let body = match req.stream() {
            Ok(stream) => match body::read_capped(stream, MAX_BODY_LEN).await {
                Ok(body) => body,
                Err(BodyError::TooLarge) => return text(413, &format!("the body is longer than {MAX_BODY_LEN} bytes")),
                Err(BodyError::Read(_)) => return text(400, "the body could not be read"),
            },
            Err(_) => Vec::new(),
        };
        let relay = Relay::new(store, WorkerClock, VaultEntries, verifier);
        match relay.handle(&route, &authorization, &body).await {
            // A 204 response must have no body, not an empty one.
            Ok(Reply::Stored) => Ok(Response::empty()?.with_status(Reply::Stored.status())),
            Ok(reply) => {
                let mut response = Response::from_bytes(reply.body())?.with_status(reply.status());
                response.headers_mut().set("content-type", "application/octet-stream")?;
                Ok(response)
            }
            Err(error) => text(error.status(), &error.to_string()),
        }
    }
}

#[cfg(feature = "runtime-testing")]
impl VaultObject {
    /// Carries out a test route's `probe` on `vault` ([`testing`]).
    async fn probe(&self, store: SqlStore<&DoDatabase>, verifier: Verifier, vault: VaultId, probe: Probe, req: &mut Request) -> Result<Response> {
        match probe {
            Probe::Create => {
                let body = match req.stream() {
                    Ok(stream) => match body::read_capped(stream, MAX_BODY_LEN).await {
                        Ok(body) => body,
                        Err(BodyError::TooLarge) => return text(413, &format!("the body is longer than {MAX_BODY_LEN} bytes")),
                        Err(BodyError::Read(_)) => return text(400, "the body could not be read"),
                    },
                    Err(_) => Vec::new(),
                };
                let relay = Relay::new(store, WorkerClock, VaultEntries, verifier);
                match relay.create(vault, &body).await {
                    Ok(head) => {
                        let mut response = Response::from_bytes(Reply::Appended(head).body())?.with_status(201);
                        response.headers_mut().set("content-type", "application/octet-stream")?;
                        Ok(response)
                    }
                    Err(error) => text(error.status(), &error.to_string()),
                }
            }
            Probe::Rollback => {
                let reached_writes = std::cell::Cell::new(false);
                let failed = self.database.transaction(|| {
                    self.database.query(&format!("CREATE TABLE {ROLLBACK_TABLE} (id INTEGER)"), &[])?;
                    self.database.query(&format!("INSERT INTO {ROLLBACK_TABLE} (id) VALUES (1)"), &[])?;
                    reached_writes.set(true);
                    Err::<(), _>(StoreError)
                });
                let kept = self.database.query(&format!("SELECT 1 FROM sqlite_master WHERE name = '{ROLLBACK_TABLE}'"), &[]);
                match (failed, reached_writes.get(), kept) {
                    (Err(StoreError), false, _) => text(500, "the transaction did not reach its writes"),
                    (Err(StoreError), true, Ok(rows)) if rows.is_empty() => text(200, "the failed transaction kept none of its changes"),
                    (Err(StoreError), true, Ok(_)) => text(500, "the failed transaction kept its table"),
                    (Ok(()), _, _) => text(500, "the transaction did not fail"),
                    (_, _, Err(_)) => text(503, "the database could not be read"),
                }
            }
        }
    }
}

/// A text response with `status`.
fn text(status: u16, message: &str) -> Result<Response> {
    let mut response = Response::ok(message)?.with_status(status);
    response.headers_mut().set("content-type", "text/plain; charset=utf-8")?;
    Ok(response)
}

/// The Worker's clock: the time of the current request.
struct WorkerClock;

impl Clock for WorkerClock {
    fn now(&self) -> u64 {
        worker::Date::now().as_millis() / 1000
    }
}

/// A Durable Object's SQLite storage.
struct DoDatabase {
    sql: SqlStorage,
    transactions: Option<TransactionStorage>,
}

impl Database for DoDatabase {
    fn query(&self, sql: &str, params: &[Param<'_>]) -> std::result::Result<Vec<Vec<Value>>, StoreError> {
        let bindings = params
            .iter()
            .map(|param| match param {
                Param::Integer(n) => SqlStorageValue::try_from_i64(*n).map_err(|_| StoreError),
                Param::Blob(bytes) => Ok(SqlStorageValue::Blob(bytes.to_vec())),
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let cursor = self.sql.exec(sql, bindings).map_err(|_| StoreError)?;
        cursor
            .raw()
            .map(|row| {
                row.map_err(|_| StoreError)?
                    .into_iter()
                    .map(|value| match value {
                        SqlStorageValue::Null => Ok(Value::Null),
                        SqlStorageValue::Integer(n) => Ok(Value::Integer(n)),
                        SqlStorageValue::Blob(bytes) => Ok(Value::Blob(bytes)),
                        _ => Err(StoreError),
                    })
                    .collect()
            })
            .collect()
    }

    fn transaction<T>(&self, op: impl FnOnce() -> std::result::Result<T, StoreError>) -> std::result::Result<T, StoreError> {
        let storage = self.transactions.as_ref().ok_or(StoreError)?;
        let mut op = Some(op);
        let mut outcome = None;
        let mut run = || {
            let result = op.take().ok_or_else(|| JsValue::from_str("the transaction ran twice"))?();
            let failed = result.is_err();
            outcome = Some(result);
            // Throwing undoes the transaction's changes.
            if failed { Err(JsValue::from_str("the transaction failed")) } else { Ok(()) }
        };
        let synced = storage.transaction_sync(&mut run);
        match (synced, outcome) {
            (Ok(_), Some(result)) => result,
            (Err(_), Some(Err(error))) => Err(error),
            // The transaction threw for another reason, or did not run `op`: nothing was kept.
            _ => Err(StoreError),
        }
    }
}
