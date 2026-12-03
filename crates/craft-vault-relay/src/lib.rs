//! The protocol between the clients of an end-to-end encrypted vault and a relay service that
//! stores and forwards the vault's ciphertext.
//!
//! - [`route`]: the protocol version, the vault and the operation of a request, read from its
//!   method and path, and the path written for a route.
//! - [`auth`]: the signature every request carries, made with the device's Ed25519 key, and the
//!   relay's checks of the signature, the time and the device's request counter.
//! - [`id`]: vault, device and item ids, and the names of stored objects.
//! - [`relay`]: the relay's per-vault state machine, which checks each request and carries it out
//!   on a [`RelayStore`], an async store whose futures need not be `Send` ([`store`]). It reads
//!   log entries through the vault's [`EntryFormat`] ([`entry`]) and bodies as lists of records
//!   ([`frame`]). [`MemoryStore`] keeps vaults in memory ([`memory`]).
//!
//! The crate does no I/O, reads no clock and builds for `wasm32-unknown-unknown`: the relay reads
//! the time from the [`Clock`] its caller gives it. It allocates one buffer for each
//! [`Route::path`], [`signed_message`] and [`Authorization::header_value`] it returns, and one for
//! the host a [`Verifier`] holds. [`sign`] and [`Verifier::check`] each build a signed message in
//! one buffer and drop it. The route and header parsers do not allocate; [`frame::split`]
//! allocates one list of slices.

pub mod auth;
pub mod entry;
pub mod frame;
pub mod id;
pub mod memory;
pub mod relay;
pub mod route;
pub mod store;
mod text;

/// The README's example, compiled and run by `cargo test --doc`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;

pub use auth::{AuthError, Authorization, Environment, Request, Verifier, body_hash, check_body_len, sign, signed_message};
pub use entry::{EntryFormat, EntryView};
pub use frame::FrameError;
pub use id::{DeviceId, IdError, ItemId, ObjectHash, VaultId};
pub use memory::MemoryStore;
pub use relay::{EntryFault, Relay, RelayError, Reply};
pub use route::{Endpoint, Method, Route, RouteError};
pub use store::{AppendBatch, Clock, Commit, CounterStamp, DeviceRecord, LogHead, RelayStore, StoreError, VaultState};
