//! The vault relay service: a front Worker and one Durable Object per vault.
//!
//! The service runs `craft-vault-relay`'s per-vault state machine on Cloudflare Workers. It stores
//! and forwards a vault's signed, encrypted log and sees only ids, keys, sizes, hashes and times.
//!
//! - [`front`]: the front Worker's checks of the declared body size, the method, the protocol
//!   version and the vault id, before a request reaches a Durable Object.
//! - [`store`]: the relay's store on one vault's SQLite database ([`db`]), whose tables
//!   [`schema`] creates and migrates.
//! - [`entry`]: the reader of the vault log's entries that the relay checks appends with.
//! - [`gate`]: the bound on the requests one vault's object serves at once.
//! - [`body`]: reading a request body up to its bound.
//! - [`config`]: the environment and host requests are signed for.
//! - `testing`, built only with the `runtime-testing` feature: the routes `cargo xtask
//!   worker-runtime` creates vaults with when it runs the Worker in the local Workers runtime.
//! - `service`, built only for `wasm32`: the Worker's `fetch` handler and the Durable Object.
//!
//! # Thread model and costs
//!
//! Each request to the front Worker runs in its own isolate with no shared state: it checks the
//! request line and `Content-Length` and makes one Durable Object call. Each vault has one Durable
//! Object, which runs one event at a time and interleaves requests only at `await`s outside its
//! storage: reading the body, and the relay's calls to the store, whose futures are ready when
//! made. Every store call is one synchronous SQLite transaction, so an append's head check, its
//! entry rows and its head and counter updates cannot interleave with another request. The object
//! holds at most [`gate::MAX_WAITING`] requests and bodies of at most 1 MiB each.

pub mod body;
pub mod config;
pub mod db;
pub mod entry;
pub mod front;
pub mod gate;
pub mod schema;
pub mod store;
#[cfg(feature = "runtime-testing")]
pub mod testing;

#[cfg(target_arch = "wasm32")]
mod service;
