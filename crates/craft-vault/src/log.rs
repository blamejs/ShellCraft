//! The verified log: a chain of signed entries that only grows, with the device keys its
//! device-add entries carry and the recovery key its recovery-key entries set.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Bound;

use craft_keywrap::PublicKey as WrapPublicKey;
use ed25519_dalek::VerifyingKey;

use crate::checkpoint::{KeyEntryList, MIN_CHECKPOINT_SIGNERS, VerifiedCheckpoint};
use crate::entry::{DeviceId, Entry, EntryDraft, EntryHash, EntryKind, Header, Tombstone, VaultId};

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
    /// The log already holds this entry at its sequence, so no entry was appended. From
    /// [`Log::accept_tombstone`], the checkpoint given with the tombstone still binds the log: when
    /// the log has not reached the checkpoint's sequence, the entry it takes there must have the
    /// checkpoint's hash.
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
    /// The entry conflicts with the log: another entry is held or expected at its sequence, its
    /// previous hash is not the hash of the entry before it, it is a device-add or recovery-key
    /// entry up to the enrolling device's head that the enrollment does not list, or it is an
    /// entry of another kind at a sequence the enrollment lists.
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
    /// A delete entry's body is not a sequence from 1 up to its own, or it sets a counter or a
    /// wrap-set hash.
    BadDelete,
    /// The entry is before the checkpoint the log started from, and it is not one of the
    /// checkpoint's device-add entries, recovery-key entry or current item versions. From
    /// [`Log::accept_tombstone`], it names the sequence of the checkpoint given with the
    /// tombstone: that sequence is before the start, and the log holds no hash there.
    BeforeStart {
        /// The entry's sequence.
        sequence: u64,
    },
    /// A tombstone stands for an entry that is not an item version. Device adds, the recovery key
    /// and deletes keep their bodies.
    NotRemovable,
    /// A tombstone stands for an item version that the checkpoint passed with it does not show as
    /// deleted, or that is not before the checkpoint.
    NotDeleted,
    /// The checkpoint passed with a tombstone is of another vault, or of a log whose first device
    /// is another one.
    OtherCheckpoint,
    /// Fewer than [`MIN_CHECKPOINT_SIGNERS`] of the devices whose signatures counted for the
    /// checkpoint passed with a tombstone, or to start a tracker, are devices the log adds with the
    /// same keys: the number that are.
    CheckpointSigners(usize),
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
            Self::BadDelete => f.write_str("the delete entry is malformed"),
            Self::BeforeStart { sequence } => write!(f, "entry {sequence} is before the checkpoint the log started from"),
            Self::NotRemovable => f.write_str("only an item version's body can be removed"),
            Self::NotDeleted => f.write_str("the checkpoint does not show the removed entry as deleted"),
            Self::OtherCheckpoint => f.write_str("the checkpoint is of another vault or another first device"),
            Self::CheckpointSigners(n) => write!(f, "{n} devices of the log signed the checkpoint, fewer than {MIN_CHECKPOINT_SIGNERS}"),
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
/// each, so that it can tell a fork or a rollback at any sequence, and the device-add and
/// recovery-key entries themselves, at most [`MAX_DEVICES`] + 1,
/// which a checkpoint carries; it does not keep other entry bodies, which the caller stores.
///
/// A log started from a checkpoint ([`Log::from_checkpoint`]) holds the hashes from the
/// checkpoint's sequence on, and before it only the hashes of the checkpoint's device-add and
/// recovery-key entries and current item versions.
#[derive(Clone, Debug)]
pub struct Log {
    vault: VaultId,
    first_device: DeviceId,
    first_key: VerifyingKey,
    keys: VaultKeys,
    /// The sequence of `hashes[0]`: 0, or the sequence of the checkpoint the log started from.
    start: u64,
    hashes: Vec<EntryHash>,
    /// The hashes the log holds before `start`: those of its key entries and current item versions.
    before_start: BTreeMap<u64, EntryHash>,
    key_entries: Vec<Entry>,
    /// The positions the log has not reached yet and must reach, by sequence: those of the
    /// checkpoints given with tombstones, with their key entries and current versions, and, for a
    /// log started from a checkpoint, the enrolling device's head and listed key entries, or every
    /// position past the checkpoint that the log that verified it held or expected. The entry the
    /// log takes at each sequence must have that position's hash.
    expected: BTreeMap<u64, EntryHash>,
    /// The digest of the last checkpoint the log was bound to with [`Self::bind`].
    bound: Option<EntryHash>,
    /// For a log started from a checkpoint, the digest of that checkpoint.
    origin: Option<EntryHash>,
    /// For a log started from a checkpoint verified with an enrollment, or from one verified with
    /// such a log, the enrolling device's key entries.
    listed: Option<ListedKeys>,
}

/// The key entries of an enrolling device's log, which are all the log has up to `through`, that
/// device's head.
#[derive(Clone, Debug)]
pub(crate) struct ListedKeys {
    pub(crate) entries: KeyEntryList,
    pub(crate) through: u64,
}

impl Log {
    /// An empty log of `vault`, whose first entry must be `first_device` adding itself with
    /// `first_key`.
    pub fn new(vault: VaultId, first_device: DeviceId, first_key: VerifyingKey) -> Self {
        Self {
            vault,
            first_device,
            first_key,
            keys: VaultKeys::default(),
            start: 0,
            hashes: Vec::new(),
            before_start: BTreeMap::new(),
            key_entries: Vec::new(),
            expected: BTreeMap::new(),
            bound: None,
            origin: None,
            listed: None,
        }
    }

    /// The log of a new device that starts from `checkpoint` instead of the vault's first entry.
    /// It holds the checkpoint's device-add and recovery-key entries, which
    /// [`crate::Checkpoint::verify`] checked in a chain from the first device, and its head at the
    /// checkpoint's sequence; it accepts the entries after that. Entries before the checkpoint,
    /// other than those key entries and the checkpoint's current item versions, are refused as
    /// [`LogError::BeforeStart`]. With the current versions' hashes, [`crate::check_wraps`] and
    /// [`crate::open_item`] check and open a current version's entry fetched from a back end. For
    /// a checkpoint from [`crate::Checkpoint::verify`], the entry the log takes at the enrolling
    /// device's head must have the head's hash, and [`Self::holds`] tells when the log has reached
    /// it; up to that head, the log takes only the device-add and recovery-key entries the
    /// enrollment lists, and no entry of another kind at a listed sequence. For one from
    /// [`crate::Checkpoint::verify_with_log`], the log must also reach the head that device's log
    /// had, when it is after the checkpoint, and every position after the checkpoint that log still
    /// expected, and it keeps the enrollment's list when that log had one.
    ///
    /// [`crate::HeadBook::report`] does not list a device as forked for the new log when the only
    /// proofs of its fork are heads before the checkpoint, at sequences the new log holds no hash
    /// for.
    pub fn from_checkpoint(checkpoint: &VerifiedCheckpoint) -> Self {
        checkpoint.log().clone()
    }

    /// Records `digest` as the digest of the checkpoint the log starts from.
    pub(crate) fn set_origin(&mut self, digest: EntryHash) {
        self.origin = Some(digest);
    }

    /// The digest of the checkpoint the log started from, or `None` for a log started from the
    /// vault's first entry.
    pub(crate) fn origin(&self) -> Option<EntryHash> {
        self.origin
    }

    /// Records the key entries the enrolling device listed.
    pub(crate) fn set_listed(&mut self, listed: Option<ListedKeys>) {
        self.listed = listed;
    }

    /// The key entries the enrolling device listed, for a log that [`Self::set_listed`] gave them.
    pub(crate) fn listed(&self) -> Option<&ListedKeys> {
        self.listed.as_ref()
    }

    /// Refuses the entry at `position` as a fork when it is up to the enrolling device's head and
    /// does not agree with that device's list: a device-add or recovery-key entry (`is_key_entry`)
    /// must be listed with its hash, and an entry of another kind must not be at a listed sequence.
    pub(crate) fn check_listed(&self, position: Position, is_key_entry: bool) -> Result<(), LogError> {
        let Some(listed) = self.listed.as_ref().filter(|listed| position.sequence <= listed.through) else { return Ok(()) };
        if listed.entries.hash_at(position.sequence) != is_key_entry.then_some(position.hash) {
            return Err(LogError::Fork { sequence: position.sequence });
        }
        Ok(())
    }

    /// Makes the log refuse, at `position`'s sequence, an entry with another hash than
    /// `position`'s, when the log has not reached that sequence yet.
    pub(crate) fn expect(&mut self, position: Position) {
        if self.len() <= position.sequence {
            self.expected.insert(position.sequence, position.hash);
        }
    }

    /// Makes the log expect `checkpoint`'s head and each of its key entries and current versions
    /// that the log has not reached, once [`VerifiedCheckpoint::check_for`] has accepted it. An
    /// entry that conflicts with one of them is then refused as it arrives, so the checkpoint's
    /// current versions need no second comparison with this log.
    fn bind(&mut self, checkpoint: &VerifiedCheckpoint) {
        if self.holds(checkpoint.position()) || self.bound_to(checkpoint.digest()) {
            return;
        }
        for position in checkpoint.positions() {
            self.expect(position);
        }
        self.expect(checkpoint.position());
        self.bound = Some(checkpoint.digest());
    }

    /// Whether the checkpoint with `digest` is the last one the log was bound to.
    pub(crate) fn bound_to(&self, digest: EntryHash) -> bool {
        self.bound == Some(digest)
    }

    /// Replays the key entries of a checkpoint at `position` into a new log of `vault`, as
    /// [`Self::accept`] would, and starts the log at `position`. Entries at consecutive sequences
    /// must chain, the first must be the first device adding itself, and an entry at the
    /// checkpoint's own sequence must have the checkpoint's hash. Current item versions' hashes
    /// are kept too. None may be at a key entry's sequence, and each must match any other hash held
    /// at its sequence.
    pub(crate) fn restore(
        vault: VaultId,
        first_device: DeviceId,
        first_key: VerifyingKey,
        key_entries: &[Entry],
        position: Position,
        current: impl IntoIterator<Item = Position>,
    ) -> Result<Self, LogError> {
        if position.sequence == u64::MAX {
            return Err(LogError::Full);
        }
        let mut log = Self::new(vault, first_device, first_key);
        let mut last: Option<(u64, EntryHash)> = None;
        for entry in key_entries {
            let header = entry.header();
            if header.vault != vault {
                return Err(LogError::WrongVault);
            }
            if header.sequence > position.sequence {
                return Err(LogError::Gap { expected: position.sequence, found: header.sequence });
            }
            match last {
                None if header.sequence != 0 => return Err(LogError::BadFirstEntry),
                None if header.previous != EntryHash::ZERO => return Err(LogError::Fork { sequence: 0 }),
                Some((s, _)) if header.sequence <= s => return Err(LogError::Fork { sequence: header.sequence }),
                Some((s, h)) if header.sequence == s + 1 && header.previous != h => return Err(LogError::Fork { sequence: header.sequence }),
                _ => {}
            }
            if header.sequence == position.sequence && entry.hash() != position.hash {
                return Err(LogError::Fork { sequence: header.sequence });
            }
            // The checkpoint decoder reads no other kind; a key list built in memory is checked too.
            if !matches!(header.kind, EntryKind::DeviceAdd | EntryKind::RecoveryKey) {
                return Err(LogError::BadDeviceAdd);
            }
            let signer = log.signer(header, entry, header.sequence == 0)?;
            if !entry.signed_by(&signer) {
                return Err(LogError::BadSignature);
            }
            log.apply_kind(entry)?;
            log.before_start.insert(header.sequence, entry.hash());
            log.key_entries.push(entry.clone());
            last = Some((header.sequence, entry.hash()));
        }
        if last.is_none() {
            return Err(LogError::BadFirstEntry);
        }
        log.before_start.remove(&position.sequence);
        log.start = position.sequence;
        log.hashes = vec![position.hash];
        for version in current {
            if version.sequence > position.sequence {
                return Err(LogError::Gap { expected: position.sequence, found: version.sequence });
            }
            let at_key_entry = log.key_entries.iter().any(|entry| entry.header().sequence == version.sequence);
            if at_key_entry || log.hash_at(version.sequence).is_some_and(|hash| hash != version.hash) {
                return Err(LogError::Fork { sequence: version.sequence });
            }
            if version.sequence < log.start {
                log.before_start.insert(version.sequence, version.hash);
            }
        }
        Ok(log)
    }

    /// The vault.
    pub fn vault(&self) -> VaultId {
        self.vault
    }

    /// The vault's first device and its key, which the log was opened with.
    pub fn first_device(&self) -> (DeviceId, &VerifyingKey) {
        (self.first_device, &self.first_key)
    }

    /// The number of entries, counting those before the checkpoint a log started from: the
    /// sequence of the next entry.
    pub fn len(&self) -> u64 {
        self.start + self.hashes.len() as u64
    }

    /// Whether the log holds no entry yet.
    pub fn is_empty(&self) -> bool {
        self.hashes.is_empty()
    }

    /// The sequence from which the log holds every entry's hash: 0, or the sequence of the
    /// checkpoint it started from.
    pub fn start(&self) -> u64 {
        self.start
    }

    /// The last entry's position, or `None` for an empty log.
    pub fn head(&self) -> Option<Position> {
        let hash = *self.hashes.last()?;
        Some(Position { sequence: self.len() - 1, hash })
    }

    /// The hash of the entry at `sequence`, if the log holds it. Before the checkpoint a log
    /// started from, it holds the hashes of the device-add entries, recovery-key entry and current
    /// item versions recorded in the checkpoint.
    pub fn hash_at(&self, sequence: u64) -> Option<EntryHash> {
        if sequence < self.start {
            return self.before_start.get(&sequence).copied();
        }
        self.hashes.get(usize::try_from(sequence - self.start).ok()?).copied()
    }

    /// The hash the log holds at `sequence`, or else the hash it expects there.
    pub(crate) fn known_hash_at(&self, sequence: u64) -> Option<EntryHash> {
        self.hash_at(sequence).or_else(|| self.expected.get(&sequence).copied())
    }

    /// Refuses `position` as a fork when the log holds or expects another hash at its sequence.
    pub(crate) fn check_known(&self, position: Position) -> Result<(), LogError> {
        match self.known_hash_at(position.sequence) {
            Some(hash) if hash != position.hash => Err(LogError::Fork { sequence: position.sequence }),
            _ => Ok(()),
        }
    }

    /// The latest position the log has yet to reach, if it knows of one. An entry signed after the
    /// head before then would fork the chain the log is catching up with.
    pub(crate) fn must_reach(&self) -> Option<Position> {
        self.expected.last_key_value().map(|(&sequence, &hash)| Position { sequence, hash })
    }

    /// What the log knows of its chain past `sequence`: the position of each entry it holds the
    /// hash of there, and the positions it has yet to reach.
    pub(crate) fn known_after(&self, sequence: u64) -> impl Iterator<Item = Position> + '_ {
        let after = (Bound::Excluded(sequence), Bound::Unbounded);
        let recorded = self.before_start.range(after).chain(self.expected.range(after)).map(|(&sequence, &hash)| Position { sequence, hash });
        let from = sequence.saturating_add(1).clamp(self.start, self.len());
        let hashes = usize::try_from(from - self.start).ok().and_then(|skip| self.hashes.get(skip..)).unwrap_or_default();
        recorded.chain((from..).zip(hashes).map(|(sequence, &hash)| Position { sequence, hash }))
    }

    /// The device-add and recovery-key entries, in log order.
    pub(crate) fn key_entries(&self) -> &[Entry] {
        &self.key_entries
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
    /// in the vault (the first device, for the first entry) and its signature verifies. When a
    /// tombstone was accepted with a checkpoint the log has not reached yet, the entry at the
    /// checkpoint's sequence must have the checkpoint's hash, and so must the entry at the sequence
    /// of each of its key entries and current versions. In a log started from a checkpoint verified
    /// with an [`crate::Enrollment`], a device-add or recovery-key entry up to the enrolling device's
    /// head must be one the enrollment lists, and an entry of another kind must not be at a
    /// sequence it lists.
    pub fn accept(&mut self, entry: &Entry) -> Result<Accepted, LogError> {
        let header = entry.header();
        if let Some(held) = self.check_place(header, entry.hash())? {
            return Ok(held);
        }
        let signer = self.signer(header, entry, self.is_empty())?;
        if !entry.signed_by(&signer) {
            return Err(LogError::BadSignature);
        }
        self.apply_kind(entry)?;
        if matches!(header.kind, EntryKind::DeviceAdd | EntryKind::RecoveryKey) {
            self.key_entries.push(entry.clone());
        }
        self.push(entry.hash());
        Ok(Accepted::Appended)
    }

    /// Checks `tombstone`, which stands for an item version whose body was removed, and adds it at
    /// the end of the log in the entry's place, with the same checks as [`Self::accept`] except
    /// the body's.
    ///
    /// A back end may serve a tombstone only for a version that a delete entry removed before a
    /// checkpoint that two devices signed, so the log takes it only with such a `checkpoint`, of
    /// this log's vault and first device. However the checkpoint was verified, it is checked
    /// against this log as [`crate::Checkpoint::verify_with_log`] checks it, except that a log that
    /// has reached the checkpoint's head does not compare its current versions again: every key entry
    /// before the log's length must be the entry the log holds at its sequence, and, unless the log
    /// started from that checkpoint, at least [`MIN_CHECKPOINT_SIGNERS`] of the devices whose
    /// signatures counted must be devices this log adds, each with the key its signature verified
    /// with. [`crate::ItemVersions::from_checkpoint`] applies the same check. The version must be
    /// before the checkpoint and below the delete bound the checkpoint holds for its item, and
    /// when the checkpoint holds a hash at the version's sequence (a key entry's or a current
    /// version's), the tombstone must have that hash. The log then expects to reach the
    /// checkpoint's head: the entry it takes at the checkpoint's sequence, and at the sequence of
    /// each key entry and current version the checkpoint holds, must have the checkpoint's hash for
    /// it. A log already past the checkpoint must hold the checkpoint's hash at its sequence; one
    /// that holds no hash there, because it started from a later checkpoint, refuses the
    /// tombstone as [`LogError::BeforeStart`]. The log keeps this for every checkpoint it is given,
    /// also with a tombstone it already holds.
    pub fn accept_tombstone(&mut self, tombstone: &Tombstone, checkpoint: &VerifiedCheckpoint) -> Result<Accepted, LogError> {
        let header = tombstone.header();
        if checkpoint.vault() != self.vault || checkpoint.log().first_device() != self.first_device() {
            return Err(LogError::OtherCheckpoint);
        }
        checkpoint.check_for(self)?;
        if header.kind != EntryKind::Item {
            return Err(LogError::NotRemovable);
        }
        if !checkpoint.deleted(header.item, header.sequence) {
            return Err(LogError::NotDeleted);
        }
        // The checkpoint keeps the hashes of its key entries and current versions; another entry
        // at one of those sequences is of another chain.
        if checkpoint.log().hash_at(header.sequence).is_some_and(|hash| hash != tombstone.hash()) {
            return Err(LogError::Fork { sequence: header.sequence });
        }
        let held = self.check_place(header, tombstone.hash())?;
        if held.is_none() {
            if self.is_empty() {
                return Err(LogError::BadFirstEntry);
            }
            let signer = *self.device_key(header.device).ok_or(LogError::UnknownDevice(header.device))?;
            if !tombstone.signed_by(&signer) {
                return Err(LogError::BadSignature);
            }
        }
        // Every checkpoint a tombstone is taken with binds the log, including one given with a
        // tombstone the log already holds.
        self.bind(checkpoint);
        if let Some(held) = held {
            return Ok(held);
        }
        self.push(tombstone.hash());
        Ok(Accepted::Appended)
    }

    /// Checks that an entry with `header` and `hash` is the next one, or one the log holds:
    /// `Some(AlreadyHeld)` for an entry held at its sequence, `None` for the next entry, which must
    /// have the hash the log expects there and agree with the enrolling device's list.
    fn check_place(&self, header: &Header, hash: EntryHash) -> Result<Option<Accepted>, LogError> {
        if header.vault != self.vault {
            return Err(LogError::WrongVault);
        }
        let next = self.len();
        if header.sequence < next {
            return match self.hash_at(header.sequence) {
                Some(held) if held == hash => Ok(Some(Accepted::AlreadyHeld)),
                Some(_) => Err(LogError::Fork { sequence: header.sequence }),
                None => Err(LogError::BeforeStart { sequence: header.sequence }),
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
        if self.expected.get(&header.sequence).is_some_and(|&expected| expected != hash) {
            return Err(LogError::Fork { sequence: header.sequence });
        }
        let is_key_entry = matches!(header.kind, EntryKind::DeviceAdd | EntryKind::RecoveryKey);
        self.check_listed(Position { sequence: header.sequence, hash }, is_key_entry)?;
        Ok(None)
    }

    /// The key that must have signed `entry`: the first device's for the first entry (`first`),
    /// which must add that device with that key, and otherwise the signing device's.
    fn signer(&self, header: &Header, entry: &Entry, first: bool) -> Result<VerifyingKey, LogError> {
        if first {
            if header.device != self.first_device || !self.may_open_with(entry.added_device()) {
                return Err(LogError::BadFirstEntry);
            }
            return Ok(self.first_key);
        }
        self.device_key(header.device).copied().ok_or(LogError::UnknownDevice(header.device))
    }

    /// Checks what `entry`'s kind requires and keeps the keys a device add or recovery key sets.
    fn apply_kind(&mut self, entry: &Entry) -> Result<(), LogError> {
        if entry.header().kind != EntryKind::Item {
            self.keys.apply(entry.header().sequence, &entry.to_draft())?;
        }
        Ok(())
    }

    fn push(&mut self, hash: EntryHash) {
        self.hashes.push(hash);
        self.expected.remove(&(self.len() - 1));
    }

    /// Whether `added`, the device and key an entry or a draft adds, is the first device with the
    /// key the log was opened with, as in the first entry.
    pub(crate) fn may_open_with(&self, added: Option<(DeviceId, [u8; 32])>) -> bool {
        added == Some((self.first_device, *self.first_key.as_bytes()))
    }

    /// Whether the log holds the entry at `position`, which is the case for a checkpoint's head
    /// once the log has reached it.
    pub fn holds(&self, position: Position) -> bool {
        self.hash_at(position.sequence) == Some(position.hash)
    }

    /// The keys the vault holds.
    pub(crate) fn keys(&self) -> &VaultKeys {
        &self.keys
    }

    /// How a log whose head is `other` relates to this one. `None` stands for an empty log. A head
    /// with another hash than the one this log holds, or expects, at its sequence is
    /// [`Comparison::Forked`]. A head before the checkpoint a log started from is otherwise behind
    /// it; there the log holds only the hashes of key entries and current item versions.
    pub fn compare(&self, other: Option<Position>) -> Comparison {
        let Some(other) = other else {
            return if self.is_empty() { Comparison::Same } else { Comparison::Behind };
        };
        if self.known_hash_at(other.sequence).is_some_and(|hash| hash != other.hash) {
            return Comparison::Forked;
        }
        if other.sequence >= self.len() {
            Comparison::Ahead
        } else if Some(other) == self.head() {
            Comparison::Same
        } else {
            Comparison::Behind
        }
    }
}

/// Whether `key` is a point of the prime-order subgroup other than the identity, as every key made
/// from a secret key is.
pub(crate) fn is_usable_key(key: &VerifyingKey) -> bool {
    // The identity is in the prime-order subgroup, so small order is checked too.
    !key.is_weak() && key.to_edwards().is_torsion_free()
}

/// Checks the delete `draft` as the entry at `sequence`: no counter or wrap-set hash, and a body
/// that names a sequence from 1 up to the entry's own, so it deletes at least the item's first
/// possible version and nothing after itself.
fn check_delete(sequence: u64, draft: &EntryDraft) -> Result<(), LogError> {
    if draft.has_version_fields() {
        return Err(LogError::BadDelete);
    }
    match draft.deleted_below() {
        Some(below) if (1..=sequence).contains(&below) => Ok(()),
        _ => Err(LogError::BadDelete),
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
    /// them and changes nothing. An item sets none. A delete sets none either, and is refused when
    /// it is malformed or its bound is past `sequence`.
    pub(crate) fn apply(&mut self, sequence: u64, draft: &EntryDraft) -> Result<(), LogError> {
        match draft.kind() {
            EntryKind::DeviceAdd => {
                let (device, keys) = self.check_device_add(sequence, draft)?;
                self.devices.insert(device, keys);
            }
            EntryKind::RecoveryKey => self.recovery = Some(self.check_recovery_key(sequence, draft)?),
            EntryKind::Delete => check_delete(sequence, draft)?,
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
        if !is_usable_key(&key) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BatchLimits, ItemId, Outbox, OutboxError, SigningKey, WrapSecretKey, WrapStore};

    #[test]
    fn outbox_stops_at_the_last_sequence_the_log_can_accept() {
        let vault = VaultId([1; 16]);
        let device = DeviceId([2; 16]);
        let signing = SigningKey::from_bytes(&[3; 32]);
        let wrap = WrapSecretKey::from_seed(&[4; 32]);
        let mut log = Log::new(vault, device, signing.verifying_key());
        let genesis = EntryDraft::device_add(device, &signing.verifying_key(), wrap.public_key(), 0);
        log.accept(&Entry::sign(vault, 0, EntryHash::ZERO, device, &signing, &genesis)).unwrap();
        // Seed the position a checkpoint would provide without allocating its earlier entries.
        log.start = u64::MAX - 2;
        let mut outbox = Outbox::default();
        for n in [5, 6] {
            outbox.push(EntryDraft::item(ItemId([n; 16]), 1, EntryHash([n; 32]), vec![n], u64::from(n)).unwrap()).unwrap();
        }
        let wraps = WrapStore::new(vault);
        let batch = outbox.batch(&log, &wraps, device, &signing, BatchLimits::default()).unwrap();
        assert_eq!(batch.iter().map(|entry| entry.header().sequence).collect::<Vec<_>>(), [u64::MAX - 1]);
        assert_eq!(log.accept(&batch[0]), Ok(Accepted::Appended));
        outbox.acknowledge(1).unwrap();
        assert_eq!(outbox.batch(&log, &wraps, device, &signing, BatchLimits::default()), Err(OutboxError::LogFull));
        assert_eq!(outbox.len(), 1);
    }
}
