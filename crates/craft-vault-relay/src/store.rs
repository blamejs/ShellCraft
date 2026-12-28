//! What the relay keeps for each vault, the storage it keeps it in, and the clock it reads.
//!
//! [`RelayStore`] is an async trait whose futures need not be `Send`, so that a store backed by a
//! Wasm host's storage, whose calls are not `Send`, implements it as it is. The relay's state
//! machine ([`crate::Relay`]) awaits one store call at a time and never spawns. Every call that
//! changes a vault is one transaction in the store: it checks what it is told to expect and makes
//! all of its changes, or makes none and says why. Other requests may run between two calls, so
//! the state machine never relies on a value it read in an earlier call still being current.

use std::fmt;
use std::future::Future;

use crate::id::{DeviceId, ItemId, VaultId};

/// The most devices a vault holds, the first device included.
pub const MAX_DEVICES: usize = 16;

/// The end of a vault's log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LogHead {
    /// How many entries the log holds. The entry at position `n` is the `n + 1`th.
    pub len: u64,
    /// The hash of the last entry, as the entry format computes it.
    pub hash: [u8; 32],
}

/// An enrolled device as the relay keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceRecord {
    /// The device.
    pub device: DeviceId,
    /// Its Ed25519 public key, from the device-add entry that enrolled it.
    pub key: [u8; 32],
    /// The counter of the last request the relay accepted from it, 0 before the first.
    pub last_counter: u64,
}

/// A vault's log head and device list, read in one transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultState {
    /// The end of the log.
    pub head: LogHead,
    /// The enrolled devices, at most [`MAX_DEVICES`].
    pub devices: Vec<DeviceRecord>,
}

/// The request counter a change stores for the device that asked for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CounterStamp {
    /// The device.
    pub device: DeviceId,
    /// The request's counter. The store keeps it only if it is higher than the stored one.
    pub counter: u64,
}

/// Entries to append to a vault's log in one transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppendBatch<'a> {
    /// The head the entries follow. The store appends nothing unless this is still its head.
    pub expected: LogHead,
    /// The entries, in log order, as their bytes.
    pub entries: Vec<&'a [u8]>,
    /// The head after the entries.
    pub head: LogHead,
    /// The devices the entries' device adds enroll, with their public keys.
    pub added: Vec<(DeviceId, [u8; 32])>,
    /// The request's counter, stored with the entries.
    pub counter: CounterStamp,
}

/// The outcome of a transaction that changes a vault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Commit {
    /// The change is stored.
    Done,
    /// Nothing changed: the log's head is no longer the expected one. Only appends return it.
    NotHead(LogHead),
    /// Nothing changed: the stored counter for the device is not lower than the request's.
    Replayed {
        /// The stored counter.
        last: u64,
    },
    /// Nothing changed: the store holds no such vault, or no such device in it.
    NoVault,
}

/// A store call that failed. Whether a failed change was stored is unknown to the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoreError;

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the vault's storage failed")
    }
}

impl std::error::Error for StoreError {}

/// Where a relay keeps its vaults.
///
/// Every method is one transaction. The ones that change a vault also store the request's
/// [`CounterStamp`] in the same transaction, and change nothing when the device's stored counter
/// is not lower than the stamp's ([`Commit::Replayed`]) or the device is not in the vault
/// ([`Commit::NoVault`]).
///
/// The relay bounds each request, not what a vault keeps: it does not limit the length of a log or
/// the number of items with key wraps, and it never deletes either. [`crate::MemoryStore`] sets no
/// limit on them. A service whose vaults share storage needs a store that limits each vault's size
/// and fails the call that would pass the limit.
pub trait RelayStore {
    /// Creates `vault` with its first entry `genesis`, whose hash and position give `head`, and
    /// its first device. Returns false and changes nothing when the vault exists.
    fn create(&self, vault: VaultId, genesis: &[u8], head: LogHead, device: DeviceRecord) -> impl Future<Output = Result<bool, StoreError>>;

    /// The vault's head and device list, or `None` when the store holds no such vault.
    fn state(&self, vault: VaultId) -> impl Future<Output = Result<Option<VaultState>, StoreError>>;

    /// Appends the batch's entries, enrolls its devices and stores its counter, if the log's head
    /// is still `batch.expected`; otherwise returns [`Commit::NotHead`] with the current head. The
    /// counter is checked before the head, so a replay of an append that moved the head is
    /// [`Commit::Replayed`].
    fn append(&self, vault: VaultId, batch: &AppendBatch<'_>) -> impl Future<Output = Result<Commit, StoreError>>;

    /// Stores the counter of a request that changes nothing else.
    fn stamp(&self, vault: VaultId, counter: CounterStamp) -> impl Future<Output = Result<Commit, StoreError>>;

    /// The entries from position `from` on, in order: at most `max_entries`, and no more than
    /// `max_bytes` in all, except that the first entry is returned whatever its length. Empty when
    /// the log holds no entry at `from`.
    fn entries(&self, vault: VaultId, from: u64, max_entries: usize, max_bytes: usize) -> impl Future<Output = Result<Vec<Vec<u8>>, StoreError>>;

    /// Replaces the signed head that `counter.device` published.
    fn put_head(&self, vault: VaultId, counter: CounterStamp, head: &[u8]) -> impl Future<Output = Result<Commit, StoreError>>;

    /// The latest signed head of each device that published one, in device order.
    fn heads(&self, vault: VaultId) -> impl Future<Output = Result<Vec<(DeviceId, Vec<u8>)>, StoreError>>;

    /// Replaces the key wraps of `item`.
    fn put_wraps(&self, vault: VaultId, item: ItemId, counter: CounterStamp, wraps: &[u8]) -> impl Future<Output = Result<Commit, StoreError>>;

    /// The key wraps of `item`, or `None` when none are stored.
    fn wraps(&self, vault: VaultId, item: ItemId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>>;
}

/// A shared store: several relays, or a relay and its caller, can use one store.
impl<T: RelayStore + ?Sized> RelayStore for &T {
    fn create(&self, vault: VaultId, genesis: &[u8], head: LogHead, device: DeviceRecord) -> impl Future<Output = Result<bool, StoreError>> {
        (**self).create(vault, genesis, head, device)
    }

    fn state(&self, vault: VaultId) -> impl Future<Output = Result<Option<VaultState>, StoreError>> {
        (**self).state(vault)
    }

    fn append(&self, vault: VaultId, batch: &AppendBatch<'_>) -> impl Future<Output = Result<Commit, StoreError>> {
        (**self).append(vault, batch)
    }

    fn stamp(&self, vault: VaultId, counter: CounterStamp) -> impl Future<Output = Result<Commit, StoreError>> {
        (**self).stamp(vault, counter)
    }

    fn entries(&self, vault: VaultId, from: u64, max_entries: usize, max_bytes: usize) -> impl Future<Output = Result<Vec<Vec<u8>>, StoreError>> {
        (**self).entries(vault, from, max_entries, max_bytes)
    }

    fn put_head(&self, vault: VaultId, counter: CounterStamp, head: &[u8]) -> impl Future<Output = Result<Commit, StoreError>> {
        (**self).put_head(vault, counter, head)
    }

    fn heads(&self, vault: VaultId) -> impl Future<Output = Result<Vec<(DeviceId, Vec<u8>)>, StoreError>> {
        (**self).heads(vault)
    }

    fn put_wraps(&self, vault: VaultId, item: ItemId, counter: CounterStamp, wraps: &[u8]) -> impl Future<Output = Result<Commit, StoreError>> {
        (**self).put_wraps(vault, item, counter, wraps)
    }

    fn wraps(&self, vault: VaultId, item: ItemId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> {
        (**self).wraps(vault, item)
    }
}

/// The relay's clock.
pub trait Clock {
    /// The time in seconds since the Unix epoch.
    fn now(&self) -> u64;
}

impl<T: Clock + ?Sized> Clock for &T {
    fn now(&self) -> u64 {
        (**self).now()
    }
}
