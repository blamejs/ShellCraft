//! The protocol between the clients of an end-to-end encrypted vault and a relay service that
//! stores and forwards the vault's ciphertext.
//!
//! - [`route`]: the protocol version, the vault and the operation of a request, read from its
//!   method and path, and the path written for a route.
//! - [`auth`]: the signature every request carries, made with the device's Ed25519 key, and the
//!   relay's checks of the signature, the time and the device's request counter.
//! - [`id`]: vault, device and item ids, and the names of stored objects.
//!
//! The crate does no I/O, reads no clock and builds for `wasm32-unknown-unknown`. It allocates one
//! buffer for each [`Route::path`], [`signed_message`] and [`Authorization::header_value`] it
//! returns, and one for the host a [`Verifier`] holds. [`sign`] and [`Verifier::check`] each build
//! a signed message in one buffer and drop it. The parsers do not allocate.

pub mod auth;
pub mod id;
pub mod route;
mod text;

/// The README's example, compiled and run by `cargo test --doc`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;

pub use auth::{AuthError, Authorization, Environment, Request, Verifier, body_hash, check_body_len, sign, signed_message};
pub use id::{DeviceId, IdError, ItemId, ObjectHash, VaultId};
pub use route::{Endpoint, Method, Route, RouteError};
