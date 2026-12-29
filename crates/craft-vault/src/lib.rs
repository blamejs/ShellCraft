//! An end-to-end encrypted vault's log: signed entries in one hash chain, the signed heads that
//! detect rollback, forks and withheld entries, the outbox of writes not yet sent, and the per-item
//! keys and sync scopes that items are sealed with.
//!
//! - [`Entry`] is one signed log entry: a fixed header (vault, sequence, previous hash, device,
//!   time, item, Lamport counter, wrap-set hash, body hash and length), an Ed25519 signature over
//!   it, and a body of at most [`MAX_BODY`] bytes that the caller has already sealed. The entry's
//!   BLAKE3 hash covers the header and the signature; the next entry names it as its previous
//!   hash.
//! - [`Log`] verifies entries in order. It takes signing keys and wrap keys only from device-add
//!   entries it has verified, in a chain that starts at the vault's first device, whose id and key
//!   the caller supplies, and the recovery key only from a recovery-key entry at sequence 1, which
//!   only the first device can sign. It refuses an entry from another vault, a gap, a fork, an
//!   unknown device, a bad signature, a malformed device add or recovery key, a recovery key set
//!   after the vault's creation, a wrap key already in use, and a 17th device.
//! - [`SignedHead`] is a device's signed statement of the last entry it holds. [`HeadBook`] keeps
//!   the newest head of each device and reports forks, devices ahead of the log, back ends that
//!   withhold entries, and whether a recent head from another device confirms this device's view.
//! - [`Outbox`] holds this device's writes, oldest first, within stated bounds, and signs them
//!   into batches that follow the log's current head, so that a batch refused because another
//!   device wrote first is signed again after the new head. A batch ends before an item draft
//!   whose wraps leave out a device the vault will hold before it, and [`Outbox::stale`] lists
//!   those drafts so the caller can wrap them again.
//! - Every item version is sealed with XChaCha20-Poly1305 under the item's own [`ItemKey`], with
//!   the vault, the item, the writing device, its Lamport counter, the class, the key generation, the [`Scope`] and the
//!   [`Basis`] as associated data. [`seal_under_vault_key`] seals the item key under a key derived from the
//!   [`VaultKey`], for items whose scope is all enrolled devices. [`seal_wrapped`] and
//!   [`wrap_to_scope`] wrap it instead to each device of the scope and to the recovery key, in
//!   signed [`WrapRecord`]s kept in a [`WrapStore`] apart from the log; the entry carries their
//!   [`wrap_set_hash`]. [`open_item`] checks the wraps with [`check_wraps`] before it opens
//!   anything.
//! - A [`Class::Secret`] item carries an [`Access`] rule in its header: the user's presence on
//!   every use, presence or a grace period after it, or no presence for items used on every call.
//!   [`open_item`] refuses a secret that needs presence; [`open_secret`] opens it with a
//!   [`Grant`] for that one entry, which a [`PresenceGate`] gives after the caller confirms the
//!   user's presence or within the item's grace period, by the caller's clock.
//! - [`ItemVersions`] applies an item's versions in log order and keeps the current ones: a
//!   version replaces the versions its [`Basis`] names and its own device's earlier versions. The
//!   basis is in the sealed body's unencrypted header, so every device keeps the same current
//!   versions, including devices that cannot open them. [`ItemVersions::resolve`] applies the
//!   caller's [`MergeRule`] for the item's kind: the last writer wins, both versions are kept and
//!   the item is in conflict, or each field takes the value with the latest stamp
//!   ([`merge_fields`]).
//! - A delete entry ([`EntryDraft::delete`]) removes an item's versions below a bound, and a
//!   deleted version's body and wraps can then go while its header and signature stay as a
//!   [`Tombstone`]. A [`Checkpoint`] records the log at one entry: its key entries and every
//!   item's tracker state. A device that joins verifies a checkpoint that the enrolling device
//!   and at least one other device signed ([`Checkpoint::verify`], with its [`Enrollment`], which
//!   lists the enrolling device's key entries in a [`KeyEntryList`]) and starts its log
//!   ([`Log::from_checkpoint`]) and trackers ([`ItemVersions::from_checkpoint`]) from it. A device
//!   behind a delete verifies one that at least [`MIN_CHECKPOINT_SIGNERS`] devices of its own log
//!   signed ([`Checkpoint::verify_with_log`]) and takes tombstones with [`Log::accept_tombstone`].
//!   Trackers never apply a tombstone, since it has no basis.
//!
//! The crate does no I/O, reads no clock and takes its randomness from the caller: callers pass
//! the time and a [`CryptoRng`], store the entries, drafts and wrap records in their byte forms,
//! and talk to the back ends. Every record decoder takes one record and refuses trailing bytes and
//! bodies over [`MAX_BODY`] before reading them. [`read_item_header`] also refuses a body over
//! [`MAX_BODY`]. It reads the bytes after the content nonce as the ciphertext, which
//! [`open_item`] authenticates. Vault keys, item keys and opened content are zeroed when dropped.
//!
//! # Thread model and costs
//!
//! Every type is plain data owned by one thread at a time; nothing here spawns, blocks or locks.
//! Accepting an entry costs one Ed25519 strict verification and one BLAKE3 hash of the body (done
//! when the entry is decoded), and adds 32 bytes to the log; a device add or recovery key also
//! parses a 1,216-byte wrap key and keeps it. A signed head costs one verification to record. A
//! report walks the kept heads, at most one per device. Batching signs each draft once; for an item
//! draft it also reads the body's header and looks up its wrap set in the store. Sealing an item costs
//! one XChaCha20-Poly1305 pass over its content, and one more over its 32-byte key under the vault
//! key. Wrapping to a scope costs one HPKE wrap and one Ed25519 signature per recipient, at most
//! 17. Checking wraps refuses more than 17 records before reading them, and costs one Ed25519
//! verification and one BLAKE3 hash of 1,409 bytes per record; opening adds one HPKE unwrap, or one XChaCha20-Poly1305 open under the vault key, and
//! one pass over the content. Applying a version removes at most [`MAX_BASIS`] versions from the
//! current set, which holds at most one version per device, after reading at most 752 bytes of
//! the sealed body. A presence gate's grant reads the same bytes and does one map lookup among
//! at most [`GRACE_CAPACITY`] item records by default; confirming presence for an item when
//! the gate is full walks its records once. Merging fields costs one map lookup and at most one insertion per field of
//! each version. Applying a delete walks the current set once. Building a checkpoint copies each
//! tracker's state and the key entries; its digest is one BLAKE3 hash of its byte form, and
//! verifying it replays at most 17 key entries and checks at most 16 signatures; more signatures
//! are refused before any is checked. Verifying it with a log also looks up each current version
//! and copies the hash of each later entry the log holds. Accepting a tombstone costs one Ed25519
//! verification, a few lookups per key entry and signer, and two map lookups in the checkpoint. The
//! first one taken with a checkpoint the log has not reached also looks up and keeps the hash of
//! each of its current versions; so does one taken after a tombstone with another such checkpoint.

mod checkpoint;
mod codec;
mod entry;
mod head;
mod item;
mod log;
mod merge;
mod outbox;
mod secret;

pub use checkpoint::{
    CHECKPOINT_FORMAT_VERSION, CHECKPOINT_INTERVAL, CHECKPOINT_SIGNATURE_LEN, Checkpoint, CheckpointError, CheckpointSignature, Enrollment,
    KeyEntryList, MIN_CHECKPOINT_SIGNERS, VerifiedCheckpoint,
};
pub use codec::DecodeError;
pub use entry::{
    DELETE_BODY_LEN, DEVICE_ADD_BODY_LEN, DRAFT_HEADER_LEN, DeviceId, DraftError, Entry, EntryDraft, EntryHash, EntryKind, FORMAT_VERSION,
    HEADER_LEN, Header, ItemId, MAX_BODY, RECOVERY_KEY_BODY_LEN, SIGNATURE_LEN, TOMBSTONE_LEN, Tombstone, VaultId, body_hash,
};
pub use head::{
    FRESH_HEAD_MS, FUTURE_SKEW_MS, HEAD_LEN, HeadBook, HeadError, HeadReport, MAX_DEFERRED_HEADS, MAX_FORK_PROOFS, Recorded, SignedHead, ViewCheck,
};
pub use item::{
    Access, Class, Grant, Holder, ITEM_FORMAT_VERSION, ItemContext, ItemError, ItemHeader, ItemKey, KEY_LEN, MAX_GRACE_MS, NONCE_LEN, OpenedItem,
    Opener, Protection, Recipient, Scope, TAG_LEN, VaultKey, WRAP_RECORD_LEN, WrapRecord, WrapStore, Writer, check_wraps, open_item, open_secret,
    read_item_header, seal_under_vault_key, seal_wrapped, wrap_set_hash, wrap_to_scope,
};
pub use log::{Accepted, Comparison, Log, LogError, MAX_DEVICES, Position};
pub use merge::{Basis, Current, ItemVersions, MAX_BASIS, MergeError, MergeRule, Resolved, Stamped, VersionId, merge_fields};
pub use outbox::{BatchLimits, Outbox, OutboxError, OutboxLimits, StaleDraft};
pub use secret::{GRACE_CAPACITY, PresenceGate};

/// The wrapping key types and the random number generator trait the crate's API takes,
/// re-exported so that callers use the same versions.
pub use craft_keywrap::{CryptoRng, PublicKey as WrapPublicKey, SecretKey as WrapSecretKey, UnwrapError, WrapError};
/// The Ed25519 key types the crate's API takes, re-exported so that callers use the same version.
pub use ed25519_dalek::{SigningKey, VerifyingKey};
