//! Merging the versions of one item that several devices wrote: which versions are current, and
//! what each merge rule makes of them.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::checkpoint::{ItemState, VerifiedCheckpoint};
use crate::codec::{DecodeError, Reader};
use crate::entry::{DeviceId, Entry, EntryHash, EntryKind, ItemId};
use crate::item::{Scope, read_item_header};
use crate::log::{Log, LogError, MAX_DEVICES, Position};

/// The most versions a [`Basis`] names: one current version for each of [`MAX_DEVICES`] devices.
pub const MAX_BASIS: usize = MAX_DEVICES;

/// One version of an item: the device that wrote it and the Lamport counter its entry carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VersionId {
    /// The device that wrote the version.
    pub device: DeviceId,
    /// The writer's Lamport counter for the item.
    pub counter: u64,
}

impl VersionId {
    /// The version an item entry holds.
    pub fn of(entry: &Entry) -> Self {
        Self { device: entry.header().device, counter: entry.header().counter }
    }

    /// The order in which [`ItemVersions`] lists versions: the higher counter first, and with
    /// equal counters the lower device id first.
    fn rank(&self) -> (Reverse<u64>, DeviceId) {
        (Reverse(self.counter), self.device)
    }
}

/// The versions of an item that a new version replaces: the versions its writer held as current
/// when it wrote. A writer always replaces its own earlier versions, named or not.
///
/// The writer passes it in the [`crate::ItemContext`] it seals with, and the sealed body's header
/// carries it unencrypted, so that every device holding the log reads it, whether or not the
/// device can open the item. The body's authentication tag and the entry's signature cover it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Basis(BTreeSet<VersionId>);

impl Basis {
    /// A basis naming `versions`. It refuses more than [`MAX_BASIS`] distinct versions.
    /// It stops at the first distinct version past the limit.
    pub fn new(versions: impl IntoIterator<Item = VersionId>) -> Result<Self, MergeError> {
        let mut set = BTreeSet::new();
        for version in versions {
            set.insert(version);
            if set.len() > MAX_BASIS {
                return Err(MergeError::TooManyReplaced(MAX_BASIS + 1));
            }
        }
        Ok(Self(set))
    }

    /// The versions it names, in ascending order of device id, then counter.
    pub fn versions(&self) -> impl Iterator<Item = VersionId> + '_ {
        self.0.iter().copied()
    }

    /// The highest counter among the versions it names, or 0 when it names none.
    fn max_counter(&self) -> u64 {
        self.0.iter().map(|v| v.counter).max().unwrap_or(0)
    }

    /// The length of its byte form.
    pub(crate) fn encoded_len(&self) -> usize {
        1 + (16 + 8) * self.0.len()
    }

    /// Writes its byte form: the count, then each version's device id and counter in ascending
    /// order.
    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        // `new` and `read` keep the set within MAX_BASIS, which fits in a byte.
        out.push(self.0.len() as u8);
        for v in &self.0 {
            out.extend_from_slice(&v.device.0);
            out.extend_from_slice(&v.counter.to_be_bytes());
        }
    }

    /// Reads the byte form [`Basis::write`] writes. It refuses more than [`MAX_BASIS`] versions
    /// before reading any of them, and versions that are not in ascending order or repeat.
    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let count = usize::from(r.u8()?);
        if count > MAX_BASIS {
            return Err(DecodeError::Malformed("basis"));
        }
        let mut set = BTreeSet::new();
        let mut last: Option<VersionId> = None;
        for _ in 0..count {
            let v = VersionId { device: DeviceId(r.array()?), counter: r.u64()? };
            // One canonical form: versions in ascending order, no repeats.
            if last.is_some_and(|l| l >= v) {
                return Err(DecodeError::Malformed("basis"));
            }
            last = Some(v);
            set.insert(v);
        }
        Ok(Self(set))
    }
}

/// How the current versions of an item combine. The caller picks one for each item kind and
/// passes it to [`ItemVersions::resolve`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MergeRule {
    /// The version with the higher Lamport counter wins, ties broken by the lower device id.
    /// The other versions stay in the log's history.
    LastWriter,
    /// Every current version stays current, and an item with more than one is in conflict until
    /// a version that replaces them all is written.
    KeepBoth,
    /// Each field of the current versions is merged on its own, and the field with the later
    /// stamp wins: the caller reads each version's fields and passes them to [`merge_fields`].
    PerField,
}

/// A current version: its id, the log sequence of the entry that holds it, and the hash of its
/// key-wrap set, which finds its wraps in a [`crate::WrapStore`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Current {
    /// The version.
    pub id: VersionId,
    /// The sequence of its entry in the log.
    pub sequence: u64,
    /// The wrap-set hash its entry carries; zero for an item key under the vault key.
    pub wrap_set: EntryHash,
}

/// What a merge rule makes of an item's current versions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolved {
    /// No version of the item has been applied.
    Empty,
    /// One version is the item's value.
    One(Current),
    /// Under [`MergeRule::KeepBoth`], the versions in conflict, at least two, in the order of
    /// [`ItemVersions::current`].
    Conflict(Vec<Current>),
    /// Under [`MergeRule::PerField`], the versions whose fields [`merge_fields`] merges, at least
    /// two, in the order of [`ItemVersions::current`], which is the same on every device.
    Fields(Vec<Current>),
}

/// A field's value and its stamp: the time the field was set or ended, by the clock the item kind
/// uses for it (for example the server's time).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Stamped<V> {
    /// When the field was set or ended.
    pub stamp: u64,
    /// The field's value. A field that was ended holds a value that says so, for example `None`,
    /// so that a later end replaces an earlier value.
    pub value: V,
}

/// The merge of [`MergeRule::PerField`]: every field that any of `versions` holds, with the value
/// whose stamp is the latest. With equal stamps, the value from the version listed first wins, so
/// fields passed in the order of [`Resolved::Fields`] merge to the same result on every device. A
/// field that only some versions hold keeps its value from those versions.
pub fn merge_fields<K: Ord + Clone, V: Clone>(versions: &[BTreeMap<K, Stamped<V>>]) -> BTreeMap<K, Stamped<V>> {
    let mut merged: BTreeMap<K, Stamped<V>> = BTreeMap::new();
    for fields in versions {
        for (key, field) in fields {
            if merged.get(key).is_none_or(|kept| field.stamp > kept.stamp) {
                merged.insert(key.clone(), field.clone());
            }
        }
    }
    merged
}

/// The versions of one item that a device has applied, in log order: which are current, the
/// highest counter seen, and each writer's latest counter.
///
/// A version replaces the versions its [`Basis`] names and every earlier version from its own
/// device, provided the writer is in each scope it replaces. Naming a version that has not been applied yet, or one already replaced, has no
/// effect. The basis is read from the sealed body's unencrypted header, so every device that holds
/// the log applies the same versions in the same way and keeps the same current versions, also
/// when it cannot open some of them, for example after a narrowing that left it out. The tracker
/// keeps at most one current version per device, so at most [`MAX_DEVICES`], and one counter per
/// device; replaced versions stay only in the log.
///
/// A delete signed by a device in the scope of each current version removes the current versions
/// earlier in the log than the sequence it names. Once a checkpoint that two devices signed holds the delete, a back end may serve
/// those versions as tombstones, which carry no basis; a tracker therefore never applies a
/// tombstone, and a device that reaches one starts its trackers from the checkpoint instead
/// ([`ItemVersions::from_checkpoint`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemVersions {
    item: ItemId,
    current: BTreeMap<VersionId, TrackedVersion>,
    latest: BTreeMap<DeviceId, u64>,
    max_counter: u64,
    deleted_below: u64,
    last: Option<Position>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TrackedVersion {
    pub(crate) position: Position,
    pub(crate) wrap_set: EntryHash,
    pub(crate) scope: Scope,
}

impl ItemVersions {
    /// A tracker for `item` with no version applied.
    pub fn new(item: ItemId) -> Self {
        Self { item, current: BTreeMap::new(), latest: BTreeMap::new(), max_counter: 0, deleted_below: 0, last: None }
    }

    /// The tracker of `item` as `checkpoint` holds it, for a log that holds the checkpoint's head:
    /// a log started from the checkpoint, or one that has reached it. For a log that has reached
    /// it, the checkpoint is checked against the log as [`Log::accept_tombstone`] checks it: every
    /// key entry must be the entry the log holds at its sequence, and at least
    /// [`crate::MIN_CHECKPOINT_SIGNERS`] of the devices whose signatures counted must be devices
    /// the log adds, each with the key its signature verified with. The item's current versions
    /// must match any hash the log holds at their sequences. An item the checkpoint does
    /// not hold starts with no version. The tracker applies only entries after the checkpoint, so a
    /// log that started from a later checkpoint, and does not hold all of them, is refused.
    pub fn from_checkpoint(checkpoint: &VerifiedCheckpoint, log: &Log, item: ItemId) -> Result<Self, MergeError> {
        let position = checkpoint.position();
        if checkpoint.vault() != log.vault() || position.sequence < log.start() || !log.holds(position) {
            return Err(MergeError::CheckpointNotInLog);
        }
        checkpoint.check_for(log).map_err(MergeError::CheckpointNotForLog)?;
        let mut tracker = Self::new(item);
        if let Some(state) = checkpoint.item_state(item) {
            for version in state.current.values() {
                log.check_known(version.position).map_err(MergeError::CheckpointNotForLog)?;
            }
            tracker.current = state.current.clone();
            tracker.latest = state.latest.clone();
            tracker.max_counter = state.latest.values().copied().max().unwrap_or(0);
            tracker.deleted_below = state.deleted_below;
        }
        tracker.last = Some(position);
        Ok(tracker)
    }

    /// What a checkpoint records of the tracker, or `None` when it has applied nothing.
    pub(crate) fn state(&self) -> Option<ItemState> {
        if self.latest.is_empty() && self.deleted_below == 0 {
            return None;
        }
        Some(ItemState { deleted_below: self.deleted_below, latest: self.latest.clone(), current: self.current.clone() })
    }

    /// The last entry applied, or the checkpoint's entry for a tracker that started from one and
    /// has applied nothing since.
    pub(crate) fn last(&self) -> Option<Position> {
        self.last
    }

    /// The item it tracks.
    pub fn item(&self) -> ItemId {
        self.item
    }

    /// The highest sequence below which a delete entry applied to the tracker deleted the item's
    /// versions, or 0 when none did.
    pub fn deleted_below(&self) -> u64 {
        self.deleted_below
    }

    /// Whether an enrolled device has access to every current scope of this item. A caller
    /// can check before queuing a delete. An item without a current version has no scope to grant.
    pub fn can_delete(&self, log: &Log, device: DeviceId) -> bool {
        self.last.is_some_and(|position| log.holds(position))
            && log.device_key(device).is_some()
            && !self.current.is_empty()
            && self.current.values().all(|version| version.scope.includes_device(device))
    }

    /// Applies `entry`, an entry for this item that `log` holds, later in the log than every entry
    /// applied before.
    ///
    /// For an item version, it applies the version with the basis its sealed body's header names.
    /// The body must be in the form the seal functions write, with a scope valid at that
    /// log position, and the counter higher than its
    /// writer's earlier versions of the item and than every version its basis names, and at most
    /// one higher than every version applied before. A writer takes its counter from versions
    /// earlier in the log, so the caller applies every version of the item in log order, those
    /// this device cannot open included.
    ///
    /// A delete may remove earlier versions only when its signer has access to every current
    /// scope. The writers' counters stay, so a later version still takes a higher one.
    ///
    /// A refused entry changes nothing, and every device refuses the same entries.
    ///
    /// `log` must also hold the last entry applied, or, for a tracker that started from a
    /// checkpoint and has applied nothing since, the checkpoint's entry. A caller that replaces its
    /// log with another one starts a new tracker: with [`Self::from_checkpoint`] when the new log
    /// started from a checkpoint, otherwise by applying the item's entries from the start.
    pub fn apply(&mut self, log: &Log, entry: &Entry) -> Result<(), MergeError> {
        let header = entry.header();
        if !matches!(header.kind, EntryKind::Item | EntryKind::Delete) {
            return Err(MergeError::NotAnItem);
        }
        if header.item != self.item {
            return Err(MergeError::OtherItem);
        }
        if header.vault != log.vault() || log.hash_at(header.sequence) != Some(entry.hash()) {
            return Err(MergeError::NotInLog);
        }
        if self.last.is_some_and(|last| !log.holds(last)) {
            return Err(MergeError::OtherLog);
        }
        let position = Position { sequence: header.sequence, hash: entry.hash() };
        if header.kind == EntryKind::Delete {
            if self.last.is_some_and(|last| header.sequence <= last.sequence) {
                return Err(MergeError::OutOfOrder);
            }
            // The log accepted the entry, so its body names a sequence from 1 up to its own.
            let below = entry.deleted_below().ok_or(MergeError::NotAnItem)?;
            if !self.can_delete(log, header.device) {
                return Err(MergeError::DeleteOutsideScope);
            }
            self.current.retain(|_, version| version.position.sequence >= below);
            self.deleted_below = self.deleted_below.max(below);
            self.last = Some(position);
            return Ok(());
        }
        let item = read_item_header(entry.body()).map_err(MergeError::Body)?;
        let basis = item.basis;
        if self.last.is_some_and(|last| header.sequence <= last.sequence) {
            return Err(MergeError::OutOfOrder);
        }
        if !item.scope.is_valid_at(log, header.device, header.sequence) {
            return Err(MergeError::InvalidScope);
        }
        if self.latest.get(&header.device).is_some_and(|&c| header.counter <= c) || header.counter == 0 {
            return Err(MergeError::CounterNotIncreasing);
        }
        if header.counter <= basis.max_counter() {
            return Err(MergeError::CounterNotAfterBasis);
        }
        if header.counter > self.max_counter.saturating_add(1) {
            return Err(MergeError::CounterSkipsAhead);
        }
        if self
            .current
            .iter()
            .any(|(id, version)| (id.device == header.device || basis.0.contains(id)) && !version.scope.includes_device(header.device))
        {
            return Err(MergeError::ReplaceOutsideScope);
        }
        self.current.retain(|v, _| v.device != header.device);
        for v in basis.versions() {
            self.current.remove(&v);
        }
        self.current.insert(VersionId::of(entry), TrackedVersion { position, wrap_set: header.wrap_set, scope: item.scope });
        self.latest.insert(header.device, header.counter);
        self.max_counter = self.max_counter.max(header.counter);
        self.last = Some(position);
        Ok(())
    }

    /// The current versions: the higher counter first, and with equal counters the lower device
    /// id first, so the first is the one [`MergeRule::LastWriter`] picks.
    pub fn current(&self) -> Vec<Current> {
        let mut list: Vec<Current> =
            self.current.iter().map(|(&id, version)| Current { id, sequence: version.position.sequence, wrap_set: version.wrap_set }).collect();
        list.sort_by_key(|c| c.id.rank());
        list
    }

    /// Whether the item has more than one current version.
    pub fn in_conflict(&self) -> bool {
        self.current.len() > 1
    }

    /// The basis for the next version this device writes: every current version. Writing a
    /// version with it, for example the one the user picked, ends a conflict.
    pub fn basis(&self) -> Basis {
        Basis(self.current.keys().copied().collect())
    }

    /// The Lamport counter for the next version this device writes: one more than the highest
    /// counter applied and than `pending`, the counter of this device's latest version of the item
    /// that waits in its outbox, if any. It fails when that counter would pass `u64::MAX`.
    ///
    /// When the pending version never goes out, [`Self::apply`] can refuse a version sealed after
    /// it, because its counter can skip ahead. A caller that drops the pending one removes the
    /// later ones with it, with [`Outbox::discard_item`](crate::Outbox::discard_item), and seals
    /// those it still wants again.
    pub fn next_counter(&self, pending: Option<u64>) -> Result<u64, MergeError> {
        self.max_counter.max(pending.unwrap_or(0)).checked_add(1).ok_or(MergeError::CounterExhausted)
    }

    /// What `rule` makes of the current versions. A current version may be one this device
    /// cannot open; the caller shows such an item as not readable on this device.
    pub fn resolve(&self, rule: MergeRule) -> Resolved {
        let mut list = self.current();
        match (rule, list.len()) {
            (_, 0) => Resolved::Empty,
            (MergeRule::LastWriter, _) | (_, 1) => Resolved::One(list.swap_remove(0)),
            (MergeRule::KeepBoth, _) => Resolved::Conflict(list),
            (MergeRule::PerField, _) => Resolved::Fields(list),
        }
    }
}

/// Why a version could not be applied, or a basis or counter could not be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeError {
    /// The entry is neither an item version nor a delete.
    NotAnItem,
    /// The signing device lacks access to the item's current scope.
    DeleteOutsideScope,
    /// The writer lacks access to a current version the entry would replace.
    ReplaceOutsideScope,
    /// A private scope names a different device, or an explicit scope names a device that had not enrolled.
    InvalidScope,
    /// The entry is for another item.
    OtherItem,
    /// The log does not hold the entry.
    NotInLog,
    /// The log does not hold the last entry applied, or the entry of the checkpoint the tracker
    /// started from: the tracker's versions come from another log, or from one that held more
    /// entries.
    OtherLog,
    /// The entry's body is not a sealed item in the form the seal functions write.
    Body(DecodeError),
    /// The entry is not later in the log than the versions already applied.
    OutOfOrder,
    /// The counter is zero, or not higher than an earlier version of the item from the same
    /// device.
    CounterNotIncreasing,
    /// The counter is not higher than a version the basis names.
    CounterNotAfterBasis,
    /// The counter is more than one higher than every version applied before it, so its writer
    /// cannot have taken it from versions earlier in the log.
    CounterSkipsAhead,
    /// The basis exceeds [`MAX_BASIS`]. The count is the number of distinct versions seen when
    /// the limit was passed. The basis names at least that many distinct versions.
    TooManyReplaced(usize),
    /// The next counter would pass `u64::MAX`.
    CounterExhausted,
    /// The checkpoint is of another vault, the log does not hold its head, or the log started from
    /// a later checkpoint.
    CheckpointNotInLog,
    /// The log holds the checkpoint's head but does not take the checkpoint: a key entry is not
    /// the entry the log holds at its sequence, or too few of its signers are devices of the log.
    /// The log's error.
    CheckpointNotForLog(LogError),
}

impl fmt::Display for MergeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAnItem => f.write_str("the entry is neither an item version nor a delete"),
            Self::DeleteOutsideScope => f.write_str("the signing device cannot delete an item outside its scope"),
            Self::ReplaceOutsideScope => f.write_str("the signing device cannot replace an item version outside its scope"),
            Self::InvalidScope => f.write_str("the item scope does not match the writer or the devices enrolled at that entry"),
            Self::OtherItem => f.write_str("the entry is for another item"),
            Self::NotInLog => f.write_str("the log does not hold the entry"),
            Self::OtherLog => f.write_str("the log does not hold the versions already applied"),
            Self::Body(e) => write!(f, "the entry's sealed item is malformed: {e}"),
            Self::OutOfOrder => f.write_str("the entry is not after the versions already applied"),
            Self::CounterNotIncreasing => f.write_str("the counter is not higher than the device's earlier version of the item"),
            Self::CounterNotAfterBasis => f.write_str("the counter is not higher than a version the entry replaces"),
            Self::CounterSkipsAhead => f.write_str("the counter is more than one past every earlier version of the item"),
            Self::TooManyReplaced(n) => write!(f, "the basis names at least {n} versions, more than {MAX_BASIS} allowed"),
            Self::CounterExhausted => f.write_str("the item's counter cannot go higher"),
            Self::CheckpointNotInLog => f.write_str("the log does not hold the checkpoint's head and the entries after it"),
            Self::CheckpointNotForLog(e) => write!(f, "the log does not take the checkpoint: {e}"),
        }
    }
}

impl std::error::Error for MergeError {}
