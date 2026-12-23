//! An end-to-end encrypted vault's log: signed entries in one hash chain, the signed heads that
//! detect rollback, forks and withheld entries, and the outbox of writes not yet sent.
//!
//! - [`Entry`] is one signed log entry: a fixed header (vault, sequence, previous hash, device,
//!   time, item, Lamport counter, wrap-set hash, body hash and length), an Ed25519 signature over
//!   it, and a body of at most [`MAX_BODY`] bytes that the caller has already sealed. The entry's
//!   BLAKE3 hash covers the header and the signature; the next entry names it as its previous
//!   hash.
//! - [`Log`] verifies entries in order. It takes signing keys only from device-add entries it has
//!   verified, in a chain that starts at the vault's first device, whose id and key the caller
//!   supplies. It refuses an entry from another vault, a gap, a fork, an unknown device, a bad
//!   signature, a malformed device add, and a 17th device.
//! - [`SignedHead`] is a device's signed statement of the last entry it holds. [`HeadBook`] keeps
//!   the newest head of each device and reports forks, devices ahead of the log, back ends that
//!   withhold entries, and whether a recent head from another device confirms this device's view.
//! - [`Outbox`] holds this device's writes, oldest first, within stated bounds, and signs them
//!   into batches that follow the log's current head, so that a batch refused because another
//!   device wrote first is signed again after the new head.
//!
//! The crate does no I/O and reads no clock: callers pass the time, store the entries and
//! drafts in their byte forms, and talk to the back ends. Every decoder takes one record and
//! refuses trailing bytes and bodies over [`MAX_BODY`] before reading them.
//!
//! # Thread model and costs
//!
//! Every type is plain data owned by one thread at a time; nothing here spawns, blocks or locks.
//! Accepting an entry costs one Ed25519 strict verification and one BLAKE3 hash of the body (done
//! when the entry is decoded), and adds 32 bytes to the log. A signed head costs one verification
//! to record. A report walks the kept heads, at most one per device. Batching signs each draft
//! once.

mod codec;
mod entry;
mod head;
mod log;
mod outbox;

pub use codec::DecodeError;
pub use entry::{
    DEVICE_ADD_BODY_LEN, DRAFT_HEADER_LEN, DeviceId, DraftError, Entry, EntryDraft, EntryHash, EntryKind, FORMAT_VERSION, HEADER_LEN, Header, ItemId,
    MAX_BODY, SIGNATURE_LEN, VaultId, body_hash,
};
pub use head::{FRESH_HEAD_MS, FUTURE_SKEW_MS, HEAD_LEN, HeadBook, HeadError, HeadReport, MAX_FORK_PROOFS, Recorded, SignedHead, ViewCheck};
pub use log::{Accepted, Comparison, Log, LogError, MAX_DEVICES, Position};
pub use outbox::{BatchLimits, Outbox, OutboxError, OutboxLimits};

/// The Ed25519 key types the crate's API takes, re-exported so that callers use the same version.
pub use ed25519_dalek::{SigningKey, VerifyingKey};
