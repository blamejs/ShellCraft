//! A [`RelayStore`] in memory, for tests and for clients that run a relay in process.
//!
//! Each call runs to its end before its future is first polled, so a call is one transaction, as
//! in a store backed by a database. The store is `Send` but not `Sync`:
//! one thread at a time uses it.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::future::{Future, ready};

use crate::id::{DeviceId, ItemId, VaultId};
use crate::store::{AppendBatch, Commit, CounterStamp, DeviceRecord, LogHead, RelayStore, StoreError, VaultState};

/// One vault in a [`MemoryStore`].
#[derive(Clone, Debug)]
struct Vault {
    head: LogHead,
    entries: Vec<Vec<u8>>,
    devices: Vec<DeviceRecord>,
    heads: BTreeMap<DeviceId, Vec<u8>>,
    wraps: HashMap<ItemId, Vec<u8>>,
}

impl Vault {
    /// Stores `stamp` if it is higher than the device's stored counter.
    fn stamp(&mut self, stamp: CounterStamp) -> Commit {
        match self.devices.iter_mut().find(|d| d.device == stamp.device) {
            None => Commit::NoVault,
            Some(record) if record.last_counter >= stamp.counter => Commit::Replayed { last: record.last_counter },
            Some(record) => {
                record.last_counter = stamp.counter;
                Commit::Done
            }
        }
    }

    /// Whether `stamp` would be stored.
    fn admits(&self, stamp: CounterStamp) -> Option<Commit> {
        match self.devices.iter().find(|d| d.device == stamp.device) {
            None => Some(Commit::NoVault),
            Some(record) if record.last_counter >= stamp.counter => Some(Commit::Replayed { last: record.last_counter }),
            Some(_) => None,
        }
    }
}

/// A [`RelayStore`] that keeps its vaults in memory.
#[derive(Debug, Default)]
pub struct MemoryStore {
    vaults: RefCell<HashMap<VaultId, Vault>>,
}

impl MemoryStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs `op` on `vault` as one transaction; `None` when the store holds no such vault.
    fn with<T>(&self, vault: VaultId, op: impl FnOnce(&mut Vault) -> T) -> Result<Option<T>, StoreError> {
        let mut vaults = self.vaults.try_borrow_mut().map_err(|_| StoreError)?;
        Ok(vaults.get_mut(&vault).map(op))
    }

    /// Runs a change on `vault`: [`Commit::NoVault`] when the store holds no such vault.
    fn change(&self, vault: VaultId, op: impl FnOnce(&mut Vault) -> Commit) -> Result<Commit, StoreError> {
        self.with(vault, op).map(|commit| commit.unwrap_or(Commit::NoVault))
    }
}

impl RelayStore for MemoryStore {
    fn create(&self, vault: VaultId, genesis: &[u8], head: LogHead, device: DeviceRecord) -> impl Future<Output = Result<bool, StoreError>> {
        let created = self.vaults.try_borrow_mut().map_err(|_| StoreError).map(|mut vaults| {
            if vaults.contains_key(&vault) {
                return false;
            }
            let entries = vec![genesis.to_vec()];
            vaults.insert(vault, Vault { head, entries, devices: vec![device], heads: BTreeMap::new(), wraps: HashMap::new() });
            true
        });
        ready(created)
    }

    fn state(&self, vault: VaultId) -> impl Future<Output = Result<Option<VaultState>, StoreError>> {
        ready(self.with(vault, |v| VaultState { head: v.head, devices: v.devices.clone() }))
    }

    fn append(&self, vault: VaultId, batch: &AppendBatch<'_>) -> impl Future<Output = Result<Commit, StoreError>> {
        ready(self.change(vault, |v| {
            if v.head != batch.expected {
                return Commit::NotHead(v.head);
            }
            if let Some(refused) = v.admits(batch.counter) {
                return refused;
            }
            v.entries.extend(batch.entries.iter().map(|entry| entry.to_vec()));
            v.devices.extend(batch.added.iter().map(|&(device, key)| DeviceRecord { device, key, last_counter: 0 }));
            v.head = batch.head;
            v.stamp(batch.counter)
        }))
    }

    fn stamp(&self, vault: VaultId, counter: CounterStamp) -> impl Future<Output = Result<Commit, StoreError>> {
        ready(self.change(vault, |v| v.stamp(counter)))
    }

    fn entries(&self, vault: VaultId, from: u64, max_entries: usize, max_bytes: usize) -> impl Future<Output = Result<Vec<Vec<u8>>, StoreError>> {
        let page = self.with(vault, |v| {
            let from = usize::try_from(from).unwrap_or(usize::MAX);
            let mut total = 0usize;
            let mut page = Vec::new();
            for entry in v.entries.iter().skip(from).take(max_entries) {
                total = total.saturating_add(entry.len());
                if total > max_bytes && !page.is_empty() {
                    break;
                }
                page.push(entry.clone());
            }
            page
        });
        ready(page.map(Option::unwrap_or_default))
    }

    fn put_head(&self, vault: VaultId, counter: CounterStamp, head: &[u8]) -> impl Future<Output = Result<Commit, StoreError>> {
        ready(self.change(vault, |v| {
            let commit = v.stamp(counter);
            if commit == Commit::Done {
                v.heads.insert(counter.device, head.to_vec());
            }
            commit
        }))
    }

    fn heads(&self, vault: VaultId) -> impl Future<Output = Result<Vec<(DeviceId, Vec<u8>)>, StoreError>> {
        let heads = self.with(vault, |v| v.heads.iter().map(|(device, head)| (*device, head.clone())).collect());
        ready(heads.map(Option::unwrap_or_default))
    }

    fn put_wraps(&self, vault: VaultId, item: ItemId, counter: CounterStamp, wraps: &[u8]) -> impl Future<Output = Result<Commit, StoreError>> {
        ready(self.change(vault, |v| {
            let commit = v.stamp(counter);
            if commit == Commit::Done {
                v.wraps.insert(item, wraps.to_vec());
            }
            commit
        }))
    }

    fn wraps(&self, vault: VaultId, item: ItemId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> {
        ready(self.with(vault, |v| v.wraps.get(&item).cloned()).map(Option::flatten))
    }
}
