//! Checkpoints: a device's signed statement of the log at one entry (its head, its device-add and
//! recovery-key entries, and the state of every item that has a version or a delete), from which a
//! new device starts instead of replaying the log from its first entry.

use std::collections::BTreeMap;
use std::fmt;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

use crate::codec::{DecodeError, Reader};
use crate::entry::{DEVICE_ADD_BODY_LEN, DeviceId, Entry, EntryHash, EntryKind, HEADER_LEN, ItemId, SIGNATURE_LEN, VaultId};
use crate::item::Scope;
use crate::log::{ListedKeys, Log, LogError, MAX_DEVICES, Position, is_usable_key};
use crate::merge::{ItemVersions, TrackedVersion, VersionId};

/// How many entries a device lets the log grow by before it writes the next checkpoint. A device
/// also writes one when the user asks.
pub const CHECKPOINT_INTERVAL: u64 = 10_000;

/// The format version of checkpoints and checkpoint signatures.
pub const CHECKPOINT_FORMAT_VERSION: u16 = 2;

/// The fewest devices whose signatures make a checkpoint one that a device starts from: the device
/// that wrote it and another enrolled device that built the same checkpoint from its own log. A
/// new device also needs the enrolling device among them ([`Checkpoint::verify`]), and a device
/// that holds a log counts only devices its own log adds ([`Checkpoint::verify_with_log`]).
pub const MIN_CHECKPOINT_SIGNERS: usize = 2;

/// The length of a [`CheckpointSignature`]'s byte form.
pub const CHECKPOINT_SIGNATURE_LEN: usize = 2 + 16 + SIGNATURE_LEN;

/// The longest device-add or recovery-key entry, in bytes.
const MAX_KEY_ENTRY_LEN: usize = HEADER_LEN + SIGNATURE_LEN + DEVICE_ADD_BODY_LEN;

const CHECKPOINT_DIGEST_CONTEXT: &str = "craft-vault checkpoint v1";
const CHECKPOINT_SIGNATURE_CONTEXT: &[u8] = b"craft-vault checkpoint signature v1\0";

/// The most device-add and recovery-key entries a log holds: one per device and one recovery key.
const MAX_KEY_ENTRIES: usize = MAX_DEVICES + 1;

/// The positions of the device-add and recovery-key entries of a device's log, in log order: at
/// most [`MAX_DEVICES`] + 1 of them, each an 8-byte sequence and a 32-byte hash. The enrolling
/// device gives a new device its list in the [`Enrollment`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyEntryList(Vec<Position>);

impl KeyEntryList {
    /// The list of `positions`, which must be in ascending order of sequence. It refuses a sequence
    /// that is not higher than the one before it, and stops at the first position past
    /// [`MAX_DEVICES`] + 1.
    pub fn new(positions: impl IntoIterator<Item = Position>) -> Result<Self, CheckpointError> {
        let mut list: Vec<Position> = Vec::new();
        for position in positions {
            if list.len() == MAX_KEY_ENTRIES {
                return Err(CheckpointError::TooManyKeyEntries(MAX_KEY_ENTRIES + 1));
            }
            if list.last().is_some_and(|last| last.sequence >= position.sequence) {
                return Err(CheckpointError::KeyEntryOrder(position.sequence));
            }
            list.push(position);
        }
        Ok(Self(list))
    }

    /// The list of every device-add and recovery-key entry `log` holds, including those before the
    /// checkpoint it started from.
    pub fn of(log: &Log) -> Self {
        Self(log.key_entries().iter().map(position_of).collect())
    }

    /// The positions, in ascending order of sequence.
    pub fn positions(&self) -> impl Iterator<Item = Position> + '_ {
        self.0.iter().copied()
    }

    /// The hash the list holds at `sequence`, if it names that sequence.
    pub(crate) fn hash_at(&self, sequence: u64) -> Option<EntryHash> {
        self.0.iter().find(|p| p.sequence == sequence).map(|p| p.hash)
    }
}

/// What a new device learns at enrollment, from the enrolling device and not from a back end: the
/// vault, its first device and that device's key, the enrolling device and its key, which the user
/// confirmed with the fingerprint both screens show, the enrolling device's head, and the positions
/// of the device-add and recovery-key entries its log holds up to that head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Enrollment {
    /// The vault the device joins.
    pub vault: VaultId,
    /// The vault's first device.
    pub first_device: DeviceId,
    /// The first device's key.
    pub first_key: VerifyingKey,
    /// The enrolling device.
    pub device: DeviceId,
    /// The enrolling device's key.
    pub key: VerifyingKey,
    /// The enrolling device's head when it showed the enrollment code.
    pub head: Position,
    /// The device-add and recovery-key entries of the enrolling device's log up to `head`
    /// ([`KeyEntryList::of`]).
    pub key_entries: KeyEntryList,
}

/// What a checkpoint records of one item: the delete bound, each writer's latest counter, and the
/// current versions with their entries' sequences, entry hashes, wrap-set hashes and scopes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ItemState {
    pub(crate) deleted_below: u64,
    pub(crate) latest: BTreeMap<DeviceId, u64>,
    pub(crate) current: BTreeMap<VersionId, TrackedVersion>,
}

/// The log at one entry, as a device has verified it: the entry's position, the vault's
/// device-add and recovery-key entries, and, for every item the caller tracks, what its
/// [`ItemVersions`] tracker holds: the current versions with their sequences, entry hashes and
/// wrap-set hashes and scopes, each writer's latest counter, and the sequence below which a delete removed
/// the item's versions.
///
/// Every device that holds the log up to the same entry and tracks the same items builds the same
/// checkpoint, byte for byte, so a second device checks the writer's checkpoint by building its
/// own and signs it only when the two are equal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    vault: VaultId,
    position: Position,
    key_entries: Vec<Entry>,
    items: BTreeMap<ItemId, ItemState>,
}

impl Checkpoint {
    /// The checkpoint of `log` at its head, holding the state of each of `trackers`. Each tracker
    /// must have applied every entry of its item up to the head and none after it; the caller
    /// passes one for every item that has a version or a delete in the log. The log holds no item
    /// ids, so a missing tracker, or one that has not applied every entry, is not found here. A
    /// tracker whose last entry `log` does not hold is refused. A tracker that has applied nothing
    /// is left out.
    pub fn build<'a>(log: &Log, trackers: impl IntoIterator<Item = &'a ItemVersions>) -> Result<Self, CheckpointError> {
        let position = log.head().ok_or(CheckpointError::EmptyLog)?;
        let mut items = BTreeMap::new();
        for tracker in trackers {
            if let Some(last) = tracker.last() {
                if last.sequence > position.sequence {
                    return Err(CheckpointError::TrackerAhead(tracker.item()));
                }
                if !log.holds(last) {
                    return Err(CheckpointError::TrackerOtherLog(tracker.item()));
                }
            }
            let Some(state) = tracker.state() else { continue };
            if items.insert(tracker.item(), state).is_some() {
                return Err(CheckpointError::DuplicateItem(tracker.item()));
            }
        }
        if u32::try_from(items.len()).is_err() {
            return Err(CheckpointError::TooManyItems(items.len()));
        }
        Ok(Self { vault: log.vault(), position, key_entries: log.key_entries().to_vec(), items })
    }

    /// The vault.
    pub fn vault(&self) -> VaultId {
        self.vault
    }

    /// The entry the checkpoint is at: its sequence and hash.
    pub fn position(&self) -> Position {
        self.position
    }

    /// The items it holds, in id order.
    pub fn items(&self) -> impl Iterator<Item = ItemId> + '_ {
        self.items.keys().copied()
    }

    /// The BLAKE3 hash of its byte form, which devices sign.
    pub fn digest(&self) -> EntryHash {
        EntryHash(blake3::derive_key(CHECKPOINT_DIGEST_CONTEXT, &self.to_bytes()))
    }

    /// `device`'s signature of the checkpoint, made with `key`.
    pub fn sign(&self, device: DeviceId, key: &SigningKey) -> CheckpointSignature {
        let signature = key.sign(&signed_message(&self.digest())).to_bytes();
        CheckpointSignature { device, signature }
    }

    /// Checks the checkpoint and `signatures` for a new device, with what `enrollment` gave it.
    ///
    /// The checkpoint must be of the enrollment's vault. The device-add and recovery-key entries are
    /// replayed as the log would accept them, in a chain from the enrollment's first device adding
    /// itself with its key; entries at consecutive sequences must chain, and one at the checkpoint's
    /// own sequence must have the checkpoint's hash. No current version may be at a key entry's
    /// sequence, and one at the sequence of the checkpoint's head or of another current version must
    /// have the same entry hash. Every writer an item's state names must be a device those entries
    /// add. A private scope must name the version's writer, and an explicit scope must name only
    /// devices already enrolled at that version. More than [`MAX_DEVICES`] signatures are refused
    /// before the key entries are replayed.
    /// The checkpoint must be at or before the enrolling device's head, and a hash the checkpoint holds at the head's sequence must be the
    /// head's hash. The enrollment's key-entry list may hold no entry after that head, and none at
    /// the head's sequence with another hash. The checkpoint's key entries must be exactly the
    /// entries that list holds up to the checkpoint, with the same sequences and hashes, so a
    /// checkpoint that adds a device the enrolling device's log does not hold is refused, even when
    /// it is signed with the enrolling device's own key. When a key entry adds the enrolling
    /// device, it must add it with the enrollment's key, and no other device may have that key, which
    /// must be one a device-add entry may add ([`LogError::BadDeviceAdd`]). The enrolling device
    /// must have signed, checked with the enrollment's key, and at least
    /// [`MIN_CHECKPOINT_SIGNERS`] different devices must have signed in all, each other one a
    /// device the key entries add.
    ///
    /// The log [`Log::from_checkpoint`] starts from the result must reach the enrolling device's
    /// head: the entry it takes at the head's sequence must have the head's hash. Up to that head it
    /// takes a device-add or recovery-key entry only when the list holds it, and at each sequence
    /// the list names it takes only a device-add or recovery-key entry with the listed hash.
    pub fn verify(&self, enrollment: &Enrollment, signatures: &[CheckpointSignature]) -> Result<VerifiedCheckpoint, CheckpointError> {
        if self.vault != enrollment.vault {
            return Err(CheckpointError::OtherVault);
        }
        let mut log = self.key_chain(enrollment.first_device, &enrollment.first_key, signatures)?;
        let head = enrollment.head;
        if self.position.sequence > head.sequence {
            return Err(CheckpointError::PastEnrollmentHead);
        }
        if log.hash_at(head.sequence).is_some_and(|hash| hash != head.hash) {
            return Err(CheckpointError::KeyChain(LogError::Fork { sequence: head.sequence }));
        }
        self.check_enrolled(enrollment)?;
        let enroller = enrollment.device;
        // A device-add entry for the enrolling device can be after the checkpoint, so the log has
        // not always checked this key. Another device's key plus a small-order point is a different
        // key that the other device can sign with, and would let one secret key count as two signers.
        if !is_usable_key(&enrollment.key) || log.devices().any(|d| (d == enroller) != (log.device_key(d) == Some(&enrollment.key))) {
            return Err(CheckpointError::EnrollerKey(enroller));
        }
        let digest = self.digest();
        let message = signed_message(&digest);
        let mut signers = BTreeMap::new();
        for s in signatures {
            let key =
                if s.device == enroller { &enrollment.key } else { log.device_key(s.device).ok_or(CheckpointError::UnknownSigner(s.device))? };
            if key.verify_strict(&message, &Signature::from_bytes(&s.signature)).is_err() {
                return Err(CheckpointError::BadSignature(s.device));
            }
            signers.insert(s.device, *key);
        }
        if signers.len() < MIN_CHECKPOINT_SIGNERS {
            return Err(CheckpointError::NotEnoughSigners(signers.len()));
        }
        if !signers.contains_key(&enroller) {
            return Err(CheckpointError::EnrollerDidNotSign(enroller));
        }
        for listed in enrollment.key_entries.positions() {
            log.expect(listed);
        }
        log.expect(head);
        log.set_listed(Some(ListedKeys { entries: enrollment.key_entries.clone(), through: head.sequence }));
        log.set_origin(digest);
        Ok(VerifiedCheckpoint { checkpoint: self.clone(), digest, log, signers })
    }

    /// Checks `enrollment`'s key-entry list against its head, and that the checkpoint's key entries
    /// are exactly the ones the list holds up to the checkpoint.
    fn check_enrolled(&self, enrollment: &Enrollment) -> Result<(), CheckpointError> {
        let head = enrollment.head;
        for listed in enrollment.key_entries.positions() {
            if listed.sequence > head.sequence {
                return Err(CheckpointError::KeyEntryPastHead(listed.sequence));
            }
            if listed.sequence == head.sequence && listed.hash != head.hash {
                return Err(CheckpointError::KeyChain(LogError::Fork { sequence: head.sequence }));
            }
        }
        let mut listed = enrollment.key_entries.positions().take_while(|p| p.sequence <= self.position.sequence);
        let mut held = self.key_positions();
        loop {
            match (held.next(), listed.next()) {
                (None, None) => return Ok(()),
                (Some(h), Some(l)) if h == l => {}
                (Some(h), l) => {
                    let sequence = l.map_or(h.sequence, |l| l.sequence.min(h.sequence));
                    return Err(CheckpointError::KeyChain(LogError::Fork { sequence }));
                }
                (None, Some(l)) => return Err(CheckpointError::KeyChain(LogError::Fork { sequence: l.sequence })),
            }
        }
    }

    /// Checks the checkpoint and `signatures` for a device that holds `log`, such as a device
    /// behind a delete that takes tombstones with it.
    ///
    /// The checkpoint must be of `log`'s vault. The key entries, current versions and writers are
    /// checked as [`Self::verify`] checks them, from `log`'s first device, and more than
    /// [`MAX_DEVICES`] signatures are refused the same way. Every key entry before `log`'s length
    /// must be the entry `log` holds at its sequence, a later one must match any hash `log` expects
    /// there, and the checkpoint must hold every key entry of `log` up to its head. When `log`
    /// started from a checkpoint verified with an [`Enrollment`], the checkpoint's key entries up to
    /// the enrolling device's head must be the ones the enrollment lists. The hash of the
    /// checkpoint's head, and each current version's entry hash, must match any hash `log` holds or
    /// expects at its sequence; a log past the checkpoint that holds no hash at the head's sequence,
    /// because it started from a later one, refuses it as [`LogError::BeforeStart`].
    ///
    /// A signature counts only when `log` adds its device and it verifies with that
    /// device's key; one from a device that only the checkpoint's key entries add is checked
    /// with that key and not counted. At least [`MIN_CHECKPOINT_SIGNERS`] signatures must count, so a
    /// device that a checkpoint adds after `log`'s head cannot vouch for that checkpoint.
    ///
    /// The log [`Log::from_checkpoint`] starts from the result keeps what `log` knows past the
    /// checkpoint: the entry it takes at each later sequence `log` holds or expects a hash at must
    /// have that hash. For a checkpoint past `log`'s head, the signers vouch for the entries in
    /// between, which are not checked against what `log` holds or expects there.
    pub fn verify_with_log(&self, log: &Log, signatures: &[CheckpointSignature]) -> Result<VerifiedCheckpoint, CheckpointError> {
        if self.vault != log.vault() {
            return Err(CheckpointError::OtherVault);
        }
        let (first_device, first_key) = log.first_device();
        let mut chain = self.key_chain(first_device, first_key, signatures)?;
        self.check_held(log).and_then(|()| self.check_current(log)).map_err(CheckpointError::KeyChain)?;
        let digest = self.digest();
        let message = signed_message(&digest);
        let mut signers = BTreeMap::new();
        for s in signatures {
            let held = log.device_key(s.device);
            let key = held.or_else(|| chain.device_key(s.device)).ok_or(CheckpointError::UnknownSigner(s.device))?;
            if key.verify_strict(&message, &Signature::from_bytes(&s.signature)).is_err() {
                return Err(CheckpointError::BadSignature(s.device));
            }
            if held.is_some() {
                signers.insert(s.device, *key);
            }
        }
        if signers.len() < MIN_CHECKPOINT_SIGNERS {
            return Err(CheckpointError::NotEnoughSigners(signers.len()));
        }
        for position in log.known_after(self.position.sequence) {
            chain.expect(position);
        }
        chain.set_listed(log.listed().cloned());
        chain.set_origin(digest);
        Ok(VerifiedCheckpoint { checkpoint: self.clone(), digest, log: chain, signers })
    }

    /// Checks the checkpoint's key entries and head against `log`. Every key entry before `log`'s
    /// length must be the entry `log` holds at its sequence, and the checkpoint must hold every key
    /// entry of `log` up to its head, and every one an enrollment lists for `log` there. A later key
    /// entry and the checkpoint's head must match any hash `log` holds or expects at their
    /// sequences, and up to the enrolling device's head a key entry must be one the enrollment
    /// lists. A log past the checkpoint must hold a hash at the head's sequence.
    fn check_held(&self, log: &Log) -> Result<(), LogError> {
        for held in self.key_positions() {
            log.check_known(held)?;
            log.check_listed(held, true)?;
            if held.sequence < log.len() && !log.holds(held) {
                return Err(LogError::Fork { sequence: held.sequence });
            }
        }
        let listed = log.listed().into_iter().flat_map(|listed| listed.entries.positions().map(|p| p.sequence));
        for sequence in log.key_entries().iter().map(|entry| entry.header().sequence).chain(listed) {
            if sequence <= self.position.sequence && !self.key_entries.iter().any(|held| held.header().sequence == sequence) {
                return Err(LogError::Fork { sequence });
            }
        }
        log.check_known(self.position)?;
        // A log past the checkpoint that keeps no hash at its sequence cannot tell whether the
        // checkpoint is of its chain.
        if self.position.sequence < log.len() && !log.holds(self.position) {
            return Err(LogError::BeforeStart { sequence: self.position.sequence });
        }
        Ok(())
    }

    /// Checks that every current version matches any hash `log` holds or expects at its sequence.
    fn check_current(&self, log: &Log) -> Result<(), LogError> {
        self.current_positions().try_for_each(|version| log.check_known(version))
    }

    /// The positions of the key entries.
    fn key_positions(&self) -> impl Iterator<Item = Position> + '_ {
        self.key_entries.iter().map(position_of)
    }

    /// The positions of the current versions.
    fn current_positions(&self) -> impl Iterator<Item = Position> + '_ {
        self.items.values().flat_map(|state| state.current.values().map(|version| version.position))
    }

    /// The log the key entries make, replayed from `first_device` adding itself with `first_key`,
    /// after the checks [`Self::verify`] describes for the key entries, current versions, writers
    /// and the number of signatures.
    fn key_chain(&self, first_device: DeviceId, first_key: &VerifyingKey, signatures: &[CheckpointSignature]) -> Result<Log, CheckpointError> {
        if signatures.len() > MAX_DEVICES {
            return Err(CheckpointError::TooManySignatures(signatures.len()));
        }
        let log = Log::restore(self.vault, first_device, *first_key, &self.key_entries, self.position, self.current_positions())
            .map_err(CheckpointError::KeyChain)?;
        for state in self.items.values() {
            if let Some(&device) = state.latest.keys().find(|&&d| log.device_key(d).is_none()) {
                return Err(CheckpointError::UnknownWriter(device));
            }
            for (id, version) in &state.current {
                if !version.scope.is_valid_at(&log, id.device, version.position.sequence) {
                    return Err(CheckpointError::InvalidScope(*id));
                }
            }
        }
        Ok(log)
    }

    /// The checkpoint's byte form: the format version, the vault, the position, the key entries
    /// (a count byte, then each entry's length and bytes), and the items (a 4-byte count, then each
    /// item's id, delete bound, latest counters and current versions, in ascending order). Each
    /// current version holds its device, counter, sequence, entry hash, wrap-set hash and scope.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&CHECKPOINT_FORMAT_VERSION.to_be_bytes());
        out.extend_from_slice(&self.vault.0);
        out.extend_from_slice(&self.position.sequence.to_be_bytes());
        out.extend_from_slice(&self.position.hash.0);
        // A log holds at most MAX_DEVICES device adds and one recovery key, which fits in a byte.
        out.push(self.key_entries.len() as u8);
        for entry in &self.key_entries {
            let bytes = entry.to_bytes();
            // A key entry is at most MAX_KEY_ENTRY_LEN bytes, which fits in a u32.
            out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            out.extend_from_slice(&bytes);
        }
        // `build` and `from_bytes` keep the item count within a u32.
        out.extend_from_slice(&(self.items.len() as u32).to_be_bytes());
        for (item, state) in &self.items {
            out.extend_from_slice(&item.0);
            out.extend_from_slice(&state.deleted_below.to_be_bytes());
            // A tracker holds at most one counter and one current version per device.
            out.push(state.latest.len() as u8);
            for (device, counter) in &state.latest {
                out.extend_from_slice(&device.0);
                out.extend_from_slice(&counter.to_be_bytes());
            }
            out.push(state.current.len() as u8);
            for (id, version) in &state.current {
                out.extend_from_slice(&id.device.0);
                out.extend_from_slice(&id.counter.to_be_bytes());
                out.extend_from_slice(&version.position.sequence.to_be_bytes());
                out.extend_from_slice(&version.position.hash.0);
                out.extend_from_slice(&version.wrap_set.0);
                version.scope.write(&mut out);
            }
        }
        out
    }

    /// Reads a checkpoint written by [`Self::to_bytes`]. The bytes must hold exactly one. It
    /// refuses, before reading them, more than [`MAX_DEVICES`] + 1 key entries, a key entry longer
    /// than a device add, and more than [`MAX_DEVICES`] counters or current versions in an item;
    /// and it refuses a key entry of another kind or vault, items or versions out of ascending
    /// order or repeated, a counter of zero, a current version that is not its writer's latest or
    /// is past the checkpoint or below the delete bound, a delete bound past the checkpoint, and an
    /// item with neither a counter nor a delete. The signatures are not checked here;
    /// [`Self::verify`] checks them.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(bytes);
        let version = r.u16()?;
        if version != CHECKPOINT_FORMAT_VERSION {
            return Err(DecodeError::UnsupportedVersion(version));
        }
        let vault = VaultId(r.array()?);
        let position = Position { sequence: r.u64()?, hash: EntryHash(r.array()?) };
        let key_count = usize::from(r.u8()?);
        if key_count == 0 || key_count > MAX_KEY_ENTRIES {
            return Err(DecodeError::Malformed("checkpoint key entries"));
        }
        let mut key_entries = Vec::with_capacity(key_count);
        for _ in 0..key_count {
            let len = r.u32()?;
            if usize::try_from(len).ok().is_none_or(|n| n > MAX_KEY_ENTRY_LEN) {
                return Err(DecodeError::Malformed("checkpoint key entry"));
            }
            let entry = Entry::from_bytes(r.take(len as usize)?)?;
            let header = entry.header();
            if !matches!(header.kind, EntryKind::DeviceAdd | EntryKind::RecoveryKey) || header.vault != vault {
                return Err(DecodeError::Malformed("checkpoint key entry"));
            }
            key_entries.push(entry);
        }
        let item_count = r.u32()?;
        let mut items = BTreeMap::new();
        let mut last_item: Option<ItemId> = None;
        for _ in 0..item_count {
            let item = ItemId(r.array()?);
            if last_item.is_some_and(|l| l >= item) {
                return Err(DecodeError::Malformed("checkpoint item"));
            }
            last_item = Some(item);
            items.insert(item, read_item_state(&mut r, position.sequence)?);
        }
        r.finish()?;
        Ok(Self { vault, position, key_entries, items })
    }
}

fn read_item_state(r: &mut Reader<'_>, at: u64) -> Result<ItemState, DecodeError> {
    let malformed = DecodeError::Malformed("checkpoint item");
    let deleted_below = r.u64()?;
    if deleted_below > at {
        return Err(malformed);
    }
    let latest_count = usize::from(r.u8()?);
    if latest_count > MAX_DEVICES {
        return Err(malformed);
    }
    let mut latest = BTreeMap::new();
    let mut last: Option<DeviceId> = None;
    for _ in 0..latest_count {
        let device = DeviceId(r.array()?);
        let counter = r.u64()?;
        if last.is_some_and(|l| l >= device) || counter == 0 {
            return Err(malformed);
        }
        last = Some(device);
        latest.insert(device, counter);
    }
    if latest.is_empty() && deleted_below == 0 {
        return Err(malformed);
    }
    let current_count = usize::from(r.u8()?);
    if current_count > MAX_DEVICES {
        return Err(malformed);
    }
    let mut current = BTreeMap::new();
    let mut last: Option<VersionId> = None;
    for _ in 0..current_count {
        let version = VersionId { device: DeviceId(r.array()?), counter: r.u64()? };
        let sequence = r.u64()?;
        let hash = EntryHash(r.array()?);
        let wrap_set = EntryHash(r.array()?);
        let scope = Scope::read(r)?;
        // Ascending ids, each its writer's latest version, so at most one per device.
        if last.is_some_and(|l| l >= version) || latest.get(&version.device) != Some(&version.counter) || sequence > at || sequence < deleted_below {
            return Err(malformed);
        }
        last = Some(version);
        current.insert(version, TrackedVersion { position: Position { sequence, hash }, wrap_set, scope });
    }
    Ok(ItemState { deleted_below, latest, current })
}

fn position_of(entry: &Entry) -> Position {
    Position { sequence: entry.header().sequence, hash: entry.hash() }
}

fn signed_message(digest: &EntryHash) -> Vec<u8> {
    let mut message = Vec::with_capacity(CHECKPOINT_SIGNATURE_CONTEXT.len() + 32);
    message.extend_from_slice(CHECKPOINT_SIGNATURE_CONTEXT);
    message.extend_from_slice(&digest.0);
    message
}

/// One device's signature of a checkpoint's digest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckpointSignature {
    device: DeviceId,
    signature: [u8; SIGNATURE_LEN],
}

impl CheckpointSignature {
    /// The device that signed.
    pub fn device(&self) -> DeviceId {
        self.device
    }

    /// The signature's byte form, [`CHECKPOINT_SIGNATURE_LEN`] bytes: the format version, the
    /// device and the signature.
    pub fn to_bytes(&self) -> [u8; CHECKPOINT_SIGNATURE_LEN] {
        let mut out = [0u8; CHECKPOINT_SIGNATURE_LEN];
        out[..2].copy_from_slice(&CHECKPOINT_FORMAT_VERSION.to_be_bytes());
        out[2..18].copy_from_slice(&self.device.0);
        out[18..].copy_from_slice(&self.signature);
        out
    }

    /// Reads a signature written by [`Self::to_bytes`]. It is not checked here;
    /// [`Checkpoint::verify`] checks it.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(bytes);
        let version = r.u16()?;
        if version != CHECKPOINT_FORMAT_VERSION {
            return Err(DecodeError::UnsupportedVersion(version));
        }
        let device = DeviceId(r.array()?);
        let signature = r.array()?;
        r.finish()?;
        Ok(Self { device, signature })
    }
}

/// A checkpoint that [`Checkpoint::verify`] or [`Checkpoint::verify_with_log`] accepted, with the
/// log its key entries make and the devices whose signatures counted, each with the key its
/// signature verified with. [`Log::from_checkpoint`] and [`ItemVersions::from_checkpoint`] start
/// from it, and [`Log::accept_tombstone`] takes the deletes it holds.
#[derive(Clone, Debug)]
pub struct VerifiedCheckpoint {
    checkpoint: Checkpoint,
    digest: EntryHash,
    log: Log,
    signers: BTreeMap<DeviceId, VerifyingKey>,
}

impl VerifiedCheckpoint {
    /// The checkpoint.
    pub fn checkpoint(&self) -> &Checkpoint {
        &self.checkpoint
    }

    /// The vault.
    pub fn vault(&self) -> VaultId {
        self.checkpoint.vault
    }

    /// The entry the checkpoint is at.
    pub fn position(&self) -> Position {
        self.checkpoint.position
    }

    /// The devices whose signatures counted, in id order.
    pub fn signers(&self) -> impl Iterator<Item = DeviceId> + '_ {
        self.signers.keys().copied()
    }

    /// Checks that `log` may use the checkpoint, whichever way it was verified, to take tombstones
    /// or start trackers. A log started from this checkpoint takes it without further checks.
    /// Otherwise the key entries and head are checked as in [`Checkpoint::verify_with_log`].
    /// Current versions are compared only while `log` has not reached the checkpoint's head and is
    /// not bound to the checkpoint ([`Log::bind`]); [`crate::ItemVersions::from_checkpoint`]
    /// compares its own item's. Any other log requires a few hash lookups per key entry and for the
    /// head. At least [`MIN_CHECKPOINT_SIGNERS`] of the devices whose signatures counted must be devices
    /// `log` adds, each with the key its signature verified with.
    pub(crate) fn check_for(&self, log: &Log) -> Result<(), LogError> {
        if log.origin() == Some(self.digest) {
            return Ok(());
        }
        self.checkpoint.check_held(log)?;
        if !log.holds(self.position()) && !log.bound_to(self.digest) {
            self.checkpoint.check_current(log)?;
        }
        let held = self.signers.iter().filter(|&(&device, key)| log.device_key(device) == Some(key)).count();
        if held < MIN_CHECKPOINT_SIGNERS {
            return Err(LogError::CheckpointSigners(held));
        }
        Ok(())
    }

    /// The digest of the checkpoint.
    pub(crate) fn digest(&self) -> EntryHash {
        self.digest
    }

    /// The positions of the checkpoint's key entries and current versions.
    pub(crate) fn positions(&self) -> impl Iterator<Item = Position> + '_ {
        self.checkpoint.key_positions().chain(self.checkpoint.current_positions())
    }

    /// The log its key entries make, started at its position, with its current versions' hashes
    /// and the positions it must reach: from [`Checkpoint::verify`], the enrolling device's head and
    /// listed key entries, and from [`Checkpoint::verify_with_log`], what that log knows past the
    /// checkpoint.
    pub(crate) fn log(&self) -> &Log {
        &self.log
    }

    pub(crate) fn item_state(&self, item: ItemId) -> Option<&ItemState> {
        self.checkpoint.items.get(&item)
    }

    /// Whether a delete before the checkpoint removed the version of `item` at `sequence`.
    pub(crate) fn deleted(&self, item: ItemId, sequence: u64) -> bool {
        sequence < self.checkpoint.position.sequence && self.item_state(item).is_some_and(|s| sequence < s.deleted_below)
    }
}

/// Why a checkpoint could not be built or verified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckpointError {
    /// The log holds no entry.
    EmptyLog,
    /// A tracker has applied an entry after the log's head.
    TrackerAhead(ItemId),
    /// The log does not hold the last entry a tracker has applied, so the tracker's versions come
    /// from another log.
    TrackerOtherLog(ItemId),
    /// Two trackers track the same item.
    DuplicateItem(ItemId),
    /// More items than a checkpoint's 4-byte count holds.
    TooManyItems(usize),
    /// The checkpoint is of another vault than the enrollment or the log.
    OtherVault,
    /// The key entries do not make a log from the first device, are not the ones the enrollment
    /// lists or the log holds, or a current version's hash conflicts with another hash at its
    /// sequence: the log's error for that entry.
    KeyChain(LogError),
    /// A key-entry list holds more than [`MAX_DEVICES`] + 1 positions. The count is the number seen
    /// when the limit was passed.
    TooManyKeyEntries(usize),
    /// A key-entry list is not in ascending order of sequence, or names one twice: the first
    /// sequence that is not higher than the one before it.
    KeyEntryOrder(u64),
    /// The enrollment lists a key entry after the enrolling device's head: its sequence.
    KeyEntryPastHead(u64),
    /// An item's state names a writer that no key entry adds.
    UnknownWriter(DeviceId),
    /// The scope of a current version does not match its writer or the devices enrolled at that version.
    InvalidScope(VersionId),
    /// More signatures were supplied than a vault has devices.
    TooManySignatures(usize),
    /// A signature is from a device that no key entry adds.
    UnknownSigner(DeviceId),
    /// A device's signature does not verify.
    BadSignature(DeviceId),
    /// Fewer than [`MIN_CHECKPOINT_SIGNERS`] different devices signed, counting, for a device that
    /// holds a log, only devices its log adds.
    NotEnoughSigners(usize),
    /// The checkpoint is after the enrolling device's head.
    PastEnrollmentHead,
    /// The key entries add the enrolling device with another key than the enrollment's, or add
    /// another device with the enrollment's key, or that key is not a point of the prime-order
    /// subgroup other than the identity.
    EnrollerKey(DeviceId),
    /// The enrolling device did not sign the checkpoint.
    EnrollerDidNotSign(DeviceId),
}

impl fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyLog => f.write_str("the log holds no entry"),
            Self::TrackerAhead(_) => f.write_str("a tracker has applied an entry after the log's head"),
            Self::TrackerOtherLog(_) => f.write_str("the log does not hold the entries a tracker has applied"),
            Self::DuplicateItem(_) => f.write_str("two trackers track the same item"),
            Self::TooManyItems(n) => write!(f, "{n} items are more than a checkpoint holds"),
            Self::OtherVault => f.write_str("the checkpoint is of another vault"),
            Self::KeyChain(e) => write!(f, "the checkpoint's device entries do not verify: {e}"),
            Self::TooManyKeyEntries(n) => write!(f, "the key-entry list holds at least {n} entries, more than {MAX_KEY_ENTRIES}"),
            Self::KeyEntryOrder(sequence) => write!(f, "entry {sequence} is out of order in the key-entry list"),
            Self::KeyEntryPastHead(sequence) => write!(f, "the key-entry list holds entry {sequence}, after the enrolling device's head"),
            Self::UnknownWriter(_) => f.write_str("an item names a writer that is not in the vault"),
            Self::InvalidScope(_) => f.write_str("a current version's scope does not match its writer or the devices enrolled at that version"),
            Self::TooManySignatures(n) => write!(f, "{n} signatures were supplied, more than {MAX_DEVICES}"),
            Self::UnknownSigner(_) => f.write_str("a signature is from a device that is not in the vault"),
            Self::BadSignature(_) => f.write_str("a checkpoint signature does not verify"),
            Self::NotEnoughSigners(n) => write!(f, "{n} devices signed the checkpoint, fewer than {MIN_CHECKPOINT_SIGNERS}"),
            Self::PastEnrollmentHead => f.write_str("the checkpoint is after the enrolling device's head"),
            Self::EnrollerKey(_) => f.write_str("the checkpoint's device entries do not match the enrolling device's key"),
            Self::EnrollerDidNotSign(_) => f.write_str("the enrolling device did not sign the checkpoint"),
        }
    }
}

impl std::error::Error for CheckpointError {}
