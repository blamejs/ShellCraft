//! What the relay reads from a log entry.
//!
//! The relay does not define the log's entries; the vault's clients do. An [`EntryFormat`] reads
//! the few fields the relay checks from an entry's bytes and checks its signature. The rest of an
//! entry, its sealed body included, stays opaque to the relay.

use ed25519_dalek::VerifyingKey;

use crate::id::{DeviceId, VaultId};

/// The fields of an entry that the relay checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryView {
    /// The vault the entry belongs to.
    pub vault: VaultId,
    /// The entry's place in the log, counted from 0.
    pub position: u64,
    /// The hash of the entry before it; all zeros for the first entry.
    pub previous: [u8; 32],
    /// The entry's own hash, which the next entry names as its previous hash.
    pub hash: [u8; 32],
    /// The device that signed the entry.
    pub device: DeviceId,
    /// For an entry that enrolls a device: that device and its Ed25519 public key.
    pub added: Option<(DeviceId, [u8; 32])>,
}

/// Reads the entries of a vault's log.
pub trait EntryFormat {
    /// The fields of the entry `entry`, or `None` when the bytes are not one entry.
    fn read(&self, entry: &[u8]) -> Option<EntryView>;

    /// Whether `key` made the signature of `entry`, under Ed25519's strict rules.
    fn signed_by(&self, entry: &[u8], key: &VerifyingKey) -> bool;
}
