//! The verified log: a chain of signed entries that only grows, with the device keys its
//! device-add entries carry and the recovery key its recovery-key entries set.

use std::collections::BTreeMap;
use std::fmt;

use craft_keywrap::PublicKey as WrapPublicKey;
use ed25519_dalek::VerifyingKey;

use crate::entry::{DeviceId, Entry, EntryDraft, EntryHash, EntryKind, VaultId};

/// The most devices a vault holds.
pub const MAX_DEVICES: usize = 16;

/// A place in a log: an entry's sequence and its hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Position {
    /// The entry's sequence.
    pub sequence: u64,
    /// The entry's hash.
    pub hash: EntryHash,
}

/// What [`Log::accept`] did with an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accepted {
    /// The entry was added at the end of the log.
    Appended,
    /// The log already holds this entry at its sequence, so nothing changed.
    AlreadyHeld,
}

/// How another log's head relates to this log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Comparison {
    /// The other log ends where this one does.
    Same,
    /// The other log has entries past this one's head; they can be fetched and accepted.
    Ahead,
    /// The other log ends at an entry this log holds before its head, so it is missing entries
    /// this device has already seen. From a back end, that is a rollback or withheld entries.
    Behind,
    /// The other log holds a different entry at a sequence this log holds.
    Forked,
}

/// Why [`Log::accept`] refused an entry. A refused entry leaves the log as it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogError {
    /// The entry belongs to another vault.
    WrongVault,
    /// The entry's sequence is past the next one, so entries before it are missing.
    Gap {
        /// The sequence the log accepts next.
        expected: u64,
        /// The entry's sequence.
        found: u64,
    },
    /// The entry conflicts with the log: another entry is held at its sequence, or its previous
    /// hash is not the hash of the entry before it.
    Fork {
        /// The entry's sequence.
        sequence: u64,
    },
    /// The first entry is not the first device adding itself with the key the log was opened
    /// with.
    BadFirstEntry,
    /// The entry is signed by a device the log has no verified device-add entry for.
    UnknownDevice(DeviceId),
    /// The signature does not verify against the signing device's key.
    BadSignature,
    /// A device-add entry's body is not a device id, a usable Ed25519 public key and a valid wrap
    /// key, or it sets an item, a counter or a wrap-set hash. A usable key is a point of the
    /// prime-order subgroup other than the identity, as every key made from a secret key is.
    BadDeviceAdd,
    /// A recovery-key entry's body is not a valid wrap key, or it sets an item, a counter or a
    /// wrap-set hash.
    BadRecoveryKey,
    /// A recovery-key entry is not the vault's second entry. The recovery key is set once, when
    /// the vault is created: by the first device, in the entry after the one that adds it, before
    /// any other device is in the vault.
    RecoveryKeyNotAtCreation,
    /// A device-add entry adds a device id that is already in the vault.
    DeviceAlreadyAdded(DeviceId),
    /// A device-add or recovery-key entry adds a public key that another device in the vault, or
    /// the recovery key, already has.
    KeyAlreadyAdded,
    /// A device-add entry would make the vault hold more than [`MAX_DEVICES`] devices.
    TooManyDevices,
    /// The log already holds `u64::MAX` entries.
    Full,
}

impl fmt::Display for LogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongVault => f.write_str("the entry belongs to another vault"),
            Self::Gap { expected, found } => write!(f, "entry {found} arrived before entry {expected}"),
            Self::Fork { sequence } => write!(f, "entry {sequence} conflicts with the log"),
            Self::BadFirstEntry => f.write_str("the first entry does not add the vault's first device with its key"),
            Self::UnknownDevice(_) => f.write_str("the entry is signed by a device that is not in the vault"),
            Self::BadSignature => f.write_str("the entry's signature does not verify"),
            Self::BadDeviceAdd => f.write_str("the device-add entry is malformed"),
            Self::BadRecoveryKey => f.write_str("the recovery-key entry is malformed"),
            Self::RecoveryKeyNotAtCreation => f.write_str("the recovery key can only be set when the vault is created"),
            Self::DeviceAlreadyAdded(_) => f.write_str("the device is already in the vault"),
            Self::KeyAlreadyAdded => f.write_str("another device in the vault, or the recovery key, has the same key"),
            Self::TooManyDevices => write!(f, "the vault already holds {MAX_DEVICES} devices"),
            Self::Full => f.write_str("the log holds the most entries it can"),
        }
    }
}

impl std::error::Error for LogError {}

/// A vault's log as one device has verified it.
///
/// The log takes the public keys it checks signatures against only from device-add entries it
/// has verified, in a chain that starts at the vault's first device, whose id and key the caller
/// supplies when it opens the log. It never takes a key from anywhere else: the wrap keys that
/// item keys are wrapped to come from the same device-add entries, and the recovery key from the
/// one recovery-key entry the log accepts: the vault's second entry, which only the first device
/// can sign, since no other device is in the vault yet. It keeps the hash of every entry, 32 bytes
/// each, so that it can tell a fork or a rollback at any sequence; it does not keep entry bodies,
/// which the caller stores.
#[derive(Clone, Debug)]
pub struct Log {
    vault: VaultId,
    first_device: DeviceId,
    first_key: VerifyingKey,
    keys: VaultKeys,
    hashes: Vec<EntryHash>,
}

impl Log {
    /// An empty log of `vault`, whose first entry must be `first_device` adding itself with
    /// `first_key`.
    pub fn new(vault: VaultId, first_device: DeviceId, first_key: VerifyingKey) -> Self {
        Self { vault, first_device, first_key, keys: VaultKeys::default(), hashes: Vec::new() }
    }

    /// The vault.
    pub fn vault(&self) -> VaultId {
        self.vault
    }

    /// The number of entries.
    pub fn len(&self) -> u64 {
        self.hashes.len() as u64
    }

    /// Whether the log holds no entry yet.
    pub fn is_empty(&self) -> bool {
        self.hashes.is_empty()
    }

    /// The last entry's position, or `None` for an empty log.
    pub fn head(&self) -> Option<Position> {
        let hash = *self.hashes.last()?;
        Some(Position { sequence: self.len() - 1, hash })
    }

    /// The hash of the entry at `sequence`, if the log holds it.
    pub fn hash_at(&self, sequence: u64) -> Option<EntryHash> {
        self.hashes.get(usize::try_from(sequence).ok()?).copied()
    }

    /// The key of `device`, if a verified device-add entry added it.
    pub fn device_key(&self, device: DeviceId) -> Option<&VerifyingKey> {
        self.keys.devices.get(&device).map(|k| &k.signing)
    }

    /// The key that item keys are wrapped to for `device`, if a verified device-add entry added
    /// it.
    pub fn device_wrap_key(&self, device: DeviceId) -> Option<&WrapPublicKey> {
        self.keys.devices.get(&device).map(|k| &k.wrap)
    }

    /// The sequence of the device-add entry that added `device`, if one did.
    pub fn device_added_at(&self, device: DeviceId) -> Option<u64> {
        self.keys.devices.get(&device).map(|k| k.added_at)
    }

    /// The vault's recovery public key, set by the recovery-key entry at sequence 1, if the vault
    /// was created with one.
    pub fn recovery_key(&self) -> Option<&WrapPublicKey> {
        self.keys.recovery.as_ref()
    }

    /// The devices in the vault, in id order.
    pub fn devices(&self) -> impl Iterator<Item = DeviceId> + '_ {
        self.keys.devices()
    }

    /// The device that may sign the next entry with `key`: an enrolled device with that key, or,
    /// for an empty log, the first device.
    pub(crate) fn may_sign(&self, device: DeviceId, key: &VerifyingKey) -> bool {
        if self.is_empty() {
            return device == self.first_device && key == &self.first_key;
        }
        self.device_key(device) == Some(key)
    }

    /// Checks `entry` and adds it at the end of the log.
    ///
    /// An entry the log already holds at its sequence is [`Accepted::AlreadyHeld`], so a back end
    /// that sends an entry twice is harmless. Every other entry must be the next one: its
    /// sequence is the log's length, its previous hash is the head's hash, its signer is a device
    /// in the vault (the first device, for the first entry) and its signature verifies.
    pub fn accept(&mut self, entry: &Entry) -> Result<Accepted, LogError> {
        let header = entry.header();
        if header.vault != self.vault {
            return Err(LogError::WrongVault);
        }
        let next = self.len();
        if header.sequence < next {
            return if self.hash_at(header.sequence) == Some(entry.hash()) {
                Ok(Accepted::AlreadyHeld)
            } else {
                Err(LogError::Fork { sequence: header.sequence })
            };
        }
        if header.sequence > next {
            return Err(LogError::Gap { expected: next, found: header.sequence });
        }
        if next == u64::MAX {
            return Err(LogError::Full);
        }
        let previous = self.hashes.last().copied().unwrap_or(EntryHash::ZERO);
        if header.previous != previous {
            return Err(LogError::Fork { sequence: header.sequence });
        }
        let signer = if self.is_empty() {
            if header.device != self.first_device || !self.may_open_with(entry.added_device()) {
                return Err(LogError::BadFirstEntry);
            }
            self.first_key
        } else {
            *self.device_key(header.device).ok_or(LogError::UnknownDevice(header.device))?
        };
        if !entry.signed_by(&signer) {
            return Err(LogError::BadSignature);
        }
        if header.kind != EntryKind::Item {
            self.keys.apply(header.sequence, &entry.to_draft())?;
        }
        self.hashes.push(entry.hash());
        Ok(Accepted::Appended)
    }

    /// Whether `added`, the device and key an entry or a draft adds, is the first device with the
    /// key the log was opened with, as in the first entry.
    pub(crate) fn may_open_with(&self, added: Option<(DeviceId, [u8; 32])>) -> bool {
        added == Some((self.first_device, *self.first_key.as_bytes()))
    }

    /// The keys the vault holds.
    pub(crate) fn keys(&self) -> &VaultKeys {
        &self.keys
    }

    /// How a log whose head is `other` relates to this one. `None` stands for an empty log.
    pub fn compare(&self, other: Option<Position>) -> Comparison {
        let Some(other) = other else {
            return if self.is_empty() { Comparison::Same } else { Comparison::Behind };
        };
        match self.hash_at(other.sequence) {
            None => Comparison::Ahead,
            Some(hash) if hash != other.hash => Comparison::Forked,
            Some(_) if other.sequence + 1 == self.len() => Comparison::Same,
            Some(_) => Comparison::Behind,
        }
    }
}

/// The keys a vault holds after some prefix of its log: each device's and the recovery key.
#[derive(Clone, Debug, Default)]
pub(crate) struct VaultKeys {
    devices: BTreeMap<DeviceId, DeviceKeys>,
    recovery: Option<WrapPublicKey>,
}

/// A device's keys, from its verified device-add entry, and that entry's sequence.
#[derive(Clone, Debug)]
struct DeviceKeys {
    signing: VerifyingKey,
    wrap: WrapPublicKey,
    added_at: u64,
}

impl VaultKeys {
    /// The devices, in id order.
    pub(crate) fn devices(&self) -> impl Iterator<Item = DeviceId> + '_ {
        self.devices.keys().copied()
    }

    /// Adds the keys that `draft` sets as the entry at `sequence`, or returns why a log refuses
    /// them and changes nothing. An item sets none.
    pub(crate) fn apply(&mut self, sequence: u64, draft: &EntryDraft) -> Result<(), LogError> {
        match draft.kind() {
            EntryKind::DeviceAdd => {
                let (device, keys) = self.check_device_add(sequence, draft)?;
                self.devices.insert(device, keys);
            }
            EntryKind::RecoveryKey => self.recovery = Some(self.check_recovery_key(sequence, draft)?),
            EntryKind::Item => {}
        }
        Ok(())
    }

    fn check_device_add(&self, sequence: u64, draft: &EntryDraft) -> Result<(DeviceId, DeviceKeys), LogError> {
        if draft.has_item_fields() {
            return Err(LogError::BadDeviceAdd);
        }
        let (device, key_bytes, wrap_bytes) = draft.added_keys().ok_or(LogError::BadDeviceAdd)?;
        let key = VerifyingKey::from_bytes(&key_bytes).map_err(|_| LogError::BadDeviceAdd)?;
        // The identity is in the prime-order subgroup, so small order is checked too.
        if key.is_weak() || !key.to_edwards().is_torsion_free() {
            return Err(LogError::BadDeviceAdd);
        }
        let wrap = WrapPublicKey::from_bytes(wrap_bytes).map_err(|_| LogError::BadDeviceAdd)?;
        if self.devices.contains_key(&device) {
            return Err(LogError::DeviceAlreadyAdded(device));
        }
        if self.devices.values().any(|k| k.signing == key) || self.wrap_key_held(&wrap) {
            return Err(LogError::KeyAlreadyAdded);
        }
        if self.devices.len() >= MAX_DEVICES {
            return Err(LogError::TooManyDevices);
        }
        Ok((device, DeviceKeys { signing: key, wrap, added_at: sequence }))
    }

    fn check_recovery_key(&self, sequence: u64, draft: &EntryDraft) -> Result<WrapPublicKey, LogError> {
        // At sequence 1 the vault holds only the first device, so only the first device can sign
        // this entry, and no later entry can change the recovery key.
        if sequence != 1 {
            return Err(LogError::RecoveryKeyNotAtCreation);
        }
        if draft.has_item_fields() {
            return Err(LogError::BadRecoveryKey);
        }
        let key = WrapPublicKey::from_bytes(draft.body()).map_err(|_| LogError::BadRecoveryKey)?;
        if self.wrap_key_held(&key) {
            return Err(LogError::KeyAlreadyAdded);
        }
        Ok(key)
    }

    /// Whether a device in the vault, or the recovery key, already has the wrap key `key`.
    fn wrap_key_held(&self, key: &WrapPublicKey) -> bool {
        self.devices.values().any(|k| &k.wrap == key) || self.recovery.as_ref() == Some(key)
    }
}
