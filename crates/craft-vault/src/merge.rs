//! Merging the versions of one item that several devices wrote: which versions are current, and
//! what each merge rule makes of them.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use zeroize::Zeroizing;

use crate::codec::{DecodeError, Reader};
use crate::entry::{DeviceId, Entry, EntryKind, ItemId};
use crate::log::{Log, MAX_DEVICES};

/// The format version of the basis frame at the start of an item's content.
pub const BASIS_FORMAT_VERSION: u16 = 1;

/// The most versions a [`Basis`] names: one current version for each of [`MAX_DEVICES`] devices.
pub const MAX_BASIS: usize = MAX_DEVICES;

/// The length of one version in a basis frame: the device id and the counter.
const VERSION_ID_LEN: usize = 16 + 8;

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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Basis(BTreeSet<VersionId>);

impl Basis {
    /// A basis naming `versions`. It refuses more than [`MAX_BASIS`] distinct versions.
    pub fn new(versions: impl IntoIterator<Item = VersionId>) -> Result<Self, MergeError> {
        let set: BTreeSet<VersionId> = versions.into_iter().collect();
        if set.len() > MAX_BASIS {
            return Err(MergeError::TooManyReplaced(set.len()));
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

    /// The content to seal for a new version: the basis frame followed by `content`. The copy is
    /// zeroed when dropped.
    pub fn frame(&self, content: &[u8]) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(Vec::with_capacity(2 + 1 + VERSION_ID_LEN * self.0.len() + content.len()));
        out.extend_from_slice(&BASIS_FORMAT_VERSION.to_be_bytes());
        // `new` and `split_frame` keep the set within MAX_BASIS, which fits in a byte.
        out.push(self.0.len() as u8);
        for v in &self.0 {
            out.extend_from_slice(&v.device.0);
            out.extend_from_slice(&v.counter.to_be_bytes());
        }
        out.extend_from_slice(content);
        out
    }
}

/// Splits an opened item's content into the basis frame that [`Basis::frame`] wrote and the
/// content after it. It refuses an unknown format version, more than [`MAX_BASIS`] versions, and
/// versions that are not in ascending order or repeat, before reading them.
pub fn split_frame(plaintext: &[u8]) -> Result<(Basis, &[u8]), DecodeError> {
    let mut r = Reader::new(plaintext);
    let version = r.u16()?;
    if version != BASIS_FORMAT_VERSION {
        return Err(DecodeError::UnsupportedVersion(version));
    }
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
    Ok((Basis(set), r.rest()))
}

/// How the current versions of an item combine, chosen by the caller for each item kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MergeRule {
    /// The version with the higher Lamport counter wins, ties broken by the lower device id.
    /// The other versions stay in the log's history.
    LastWriter,
    /// Every current version stays current, and an item with more than one is in conflict until
    /// a version that replaces them all is written.
    KeepBoth,
    /// The caller merges the current versions' fields with its own function, for example one
    /// where the field with the later stamp wins.
    PerField,
}

/// A current version: its id and the log sequence of the entry that holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Current {
    /// The version.
    pub id: VersionId,
    /// The sequence of its entry in the log.
    pub sequence: u64,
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
    /// Under [`MergeRule::PerField`], the versions whose fields the caller merges, at least two, in
    /// the order of [`ItemVersions::current`], so that every device folds them in the same order.
    Fields(Vec<Current>),
}

/// The versions of one item that a device has applied, in log order: which are current, the
/// highest counter seen, and each writer's latest counter.
///
/// A version replaces the versions its [`Basis`] names and every earlier version from its own
/// device. Naming a version that has not been applied yet, or one already replaced, has no
/// effect. A version this device cannot open counts toward the counters but is never current. The
/// tracker keeps at most one current version per device, so at most [`MAX_DEVICES`],
/// and one counter per device; replaced versions stay only in the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemVersions {
    item: ItemId,
    current: BTreeMap<VersionId, u64>,
    latest: BTreeMap<DeviceId, u64>,
    max_counter: u64,
    last_sequence: Option<u64>,
}

impl ItemVersions {
    /// A tracker for `item` with no version applied.
    pub fn new(item: ItemId) -> Self {
        Self { item, current: BTreeMap::new(), latest: BTreeMap::new(), max_counter: 0, last_sequence: None }
    }

    /// The item it tracks.
    pub fn item(&self) -> ItemId {
        self.item
    }

    /// Applies the version that `entry` holds, with the basis read from its opened content by
    /// [`split_frame`]. The entry must be an item entry for this item that `log` holds, later in
    /// the log than every version applied before, with a counter higher than its writer's earlier
    /// versions of the item and than every version its basis names, and at most one higher than
    /// every version applied before. A writer takes its counter from versions earlier in the log,
    /// so the caller applies every version of the item, in log order, passing each one this device
    /// cannot open to [`ItemVersions::apply_unread`]. A refused version changes nothing.
    pub fn apply(&mut self, log: &Log, entry: &Entry, basis: &Basis) -> Result<(), MergeError> {
        self.apply_version(log, entry, Some(basis))
    }

    /// Applies a version whose content this device cannot open, for example one written before a
    /// narrowing that left this device out, or written to a scope without it. Its counter is checked
    /// and counted as [`ItemVersions::apply`] does, and it replaces its writer's earlier versions,
    /// but its basis is unknown and it does not become current. A later version that names it, or
    /// that replaces every current version, is applied as usual.
    pub fn apply_unread(&mut self, log: &Log, entry: &Entry) -> Result<(), MergeError> {
        self.apply_version(log, entry, None)
    }

    fn apply_version(&mut self, log: &Log, entry: &Entry, basis: Option<&Basis>) -> Result<(), MergeError> {
        let header = entry.header();
        if header.kind != EntryKind::Item {
            return Err(MergeError::NotAnItem);
        }
        if header.item != self.item {
            return Err(MergeError::OtherItem);
        }
        if header.vault != log.vault() || log.hash_at(header.sequence) != Some(entry.hash()) {
            return Err(MergeError::NotInLog);
        }
        if self.last_sequence.is_some_and(|last| header.sequence <= last) {
            return Err(MergeError::OutOfOrder);
        }
        if self.latest.get(&header.device).is_some_and(|&c| header.counter <= c) || header.counter == 0 {
            return Err(MergeError::CounterNotIncreasing);
        }
        if basis.is_some_and(|b| header.counter <= b.max_counter()) {
            return Err(MergeError::CounterNotAfterBasis);
        }
        if header.counter > self.max_counter.saturating_add(1) {
            return Err(MergeError::CounterSkipsAhead);
        }
        self.current.retain(|v, _| v.device != header.device);
        if let Some(basis) = basis {
            for v in basis.versions() {
                self.current.remove(&v);
            }
            self.current.insert(VersionId::of(entry), header.sequence);
        }
        self.latest.insert(header.device, header.counter);
        self.max_counter = self.max_counter.max(header.counter);
        self.last_sequence = Some(header.sequence);
        Ok(())
    }

    /// The current versions: the higher counter first, and with equal counters the lower device
    /// id first, so the first is the one [`MergeRule::LastWriter`] picks.
    pub fn current(&self) -> Vec<Current> {
        let mut list: Vec<Current> = self.current.iter().map(|(&id, &sequence)| Current { id, sequence }).collect();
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
    pub fn next_counter(&self, pending: Option<u64>) -> Result<u64, MergeError> {
        self.max_counter.max(pending.unwrap_or(0)).checked_add(1).ok_or(MergeError::CounterExhausted)
    }

    /// What `rule` makes of the current versions.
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
    /// The entry is not an item entry.
    NotAnItem,
    /// The entry holds a version of another item.
    OtherItem,
    /// The log does not hold the entry.
    NotInLog,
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
    /// A basis would name more than [`MAX_BASIS`] versions.
    TooManyReplaced(usize),
    /// The next counter would pass `u64::MAX`.
    CounterExhausted,
}

impl fmt::Display for MergeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAnItem => f.write_str("the entry is not an item"),
            Self::OtherItem => f.write_str("the entry holds another item"),
            Self::NotInLog => f.write_str("the log does not hold the entry"),
            Self::OutOfOrder => f.write_str("the entry is not after the versions already applied"),
            Self::CounterNotIncreasing => f.write_str("the counter is not higher than the device's earlier version of the item"),
            Self::CounterNotAfterBasis => f.write_str("the counter is not higher than a version the entry replaces"),
            Self::CounterSkipsAhead => f.write_str("the counter is more than one past every earlier version of the item"),
            Self::TooManyReplaced(n) => write!(f, "the basis names {n} versions, more than {MAX_BASIS} allowed"),
            Self::CounterExhausted => f.write_str("the item's counter cannot go higher"),
        }
    }
}

impl std::error::Error for MergeError {}
