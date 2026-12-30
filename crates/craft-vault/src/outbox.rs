//! The outbox: writes this device made that a back end has not accepted yet, in the order they
//! were made.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use ed25519_dalek::SigningKey;

use crate::entry::{DeviceId, Entry, EntryDraft, EntryHash, EntryKind, ItemId};
use crate::item::{Protection, Recipient, Scope, WrapStore, read_item_header};
use crate::log::{Log, LogError, Position};
use crate::merge::ItemVersions;

/// The bounds of an outbox. A write past either bound is refused, so the caller can tell the user;
/// the outbox never drops a write it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutboxLimits {
    /// The most drafts held.
    pub max_drafts: usize,
    /// The most bytes held, counted as the length of the entries the drafts sign into.
    pub max_bytes: usize,
}

impl Default for OutboxLimits {
    /// 4,096 drafts and 16 MiB.
    fn default() -> Self {
        Self { max_drafts: 4096, max_bytes: 16 * 1024 * 1024 }
    }
}

/// The bounds of one batch sent to a back end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatchLimits {
    /// The most entries in a batch. A value of 0 is read as 1.
    pub max_entries: usize,
    /// The most bytes in a batch, counted as the length of its entries. A batch always holds at
    /// least one entry when the outbox has one, whatever the limits, since one entry is never
    /// longer than 1 MiB.
    pub max_bytes: usize,
}

impl Default for BatchLimits {
    /// 32 entries and 1 MiB.
    fn default() -> Self {
        Self { max_entries: 32, max_bytes: 1024 * 1024 }
    }
}

/// Why the outbox refused a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutboxError {
    /// Reconcile the in-flight submission before signing or changing its drafts.
    SubmissionPending,
    /// The supplied entries are not a nonempty, contiguous signed batch of the oldest drafts.
    InvalidSubmission,
    /// The supplied log is from a different vault than the pending submission.
    OtherVault,
    /// Adding the draft would pass a bound of [`OutboxLimits`].
    Full {
        /// The drafts held.
        drafts: usize,
        /// The bytes held.
        bytes: usize,
    },
    /// The signing device is not in the log with the given key, so the log would refuse what it
    /// signed.
    NotEnrolled(DeviceId),
    /// More drafts were acknowledged than the outbox holds.
    AcknowledgedTooMany {
        /// The drafts acknowledged.
        acknowledged: usize,
        /// The drafts held.
        held: usize,
    },
    /// The log has not reached this position, which it knows from a checkpoint or from the head of
    /// the log or device that verified one. The caller accepts the vault's entries up to it first.
    LogBehind(Position),
    /// The log is full, so no entry can follow its head.
    LogFull,
    /// The oldest draft is a version of this item whose key is wrapped per device, and its wraps
    /// leave out a device of its scope, so `check_wraps` would refuse it. [`Outbox::stale`] lists
    /// the devices.
    StaleWraps(ItemId),
    /// The signer cannot delete the item, or the caller has not supplied its current state.
    DeleteOutsideScope(ItemId),
    /// The outbox holds no draft at this index.
    NoDraft {
        /// The index asked for.
        index: usize,
        /// The drafts held.
        held: usize,
    },
    /// The draft at this index is not an item version.
    NotAnItem(usize),
    /// The log would refuse the oldest draft for this reason. A draft that adds a device the log
    /// cannot add, for example because another device added it first, or that sets the recovery
    /// key after the vault was created, is removed with [`Outbox::discard_oldest`], and so is a
    /// delete whose bound is 0 or past its own sequence.
    /// [`LogError::BadFirstEntry`] means that the log is empty and the draft is not the first
    /// device adding itself: the drafts are kept until the log holds the vault's entries.
    Refused(LogError),
}

impl fmt::Display for OutboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SubmissionPending => f.write_str("the outbox has an unresolved submission"),
            Self::InvalidSubmission => f.write_str("the submission does not match the outbox"),
            Self::OtherVault => f.write_str("the log is from a different vault than the outbox submission"),
            Self::Full { drafts, bytes } => write!(f, "the outbox is full ({drafts} writes, {bytes} bytes)"),
            Self::NotEnrolled(_) => f.write_str("the device is not in the vault with this key"),
            Self::AcknowledgedTooMany { acknowledged, held } => write!(f, "{acknowledged} writes were acknowledged, but the outbox holds {held}"),
            Self::LogBehind(position) => write!(f, "the log has not reached entry {}, which the vault already holds", position.sequence),
            Self::LogFull => f.write_str("the log holds the most entries it can"),
            Self::StaleWraps(_) => f.write_str("the oldest write's item key is not wrapped to every device of the item's scope"),
            Self::DeleteOutsideScope(_) => f.write_str("the signing device has no confirmed access to delete the item"),
            Self::NoDraft { index, held } => write!(f, "the outbox holds {held} writes, so it has none at index {index}"),
            Self::NotAnItem(index) => write!(f, "the write at index {index} is not an item"),
            Self::Refused(reason) => write!(f, "the log would refuse the oldest write: {reason}"),
        }
    }
}

impl std::error::Error for OutboxError {}

/// What the verified log can establish about the pending outbox submission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmissionProgress {
    /// No submission is pending.
    Idle,
    /// The log has not reached the remaining entries. The original entries from this index can
    /// be retried, and the outbox retains the entire submission until its outcome is known.
    Waiting {
        /// The confirmed prefix length, also the index of the first entry to retry.
        accepted: usize,
    },
    /// The log skipped this position when it started at a checkpoint. Replay the older log,
    /// including tombstones where necessary, to find out whether the entry was accepted.
    ReplayRequired(Position),
    /// Removed this many confirmed writes. Any unaccepted writes remain queued.
    Settled {
        /// The number of drafts removed from the queue.
        accepted: usize,
    },
}

/// A held draft whose item key is not wrapped to every device of the item's scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaleDraft {
    /// The draft's place in the outbox, 0 for the oldest.
    pub index: usize,
    /// The item it holds a version of.
    pub item: ItemId,
    /// The devices that need a wrap and have none in the draft's wrap set.
    pub missing: BTreeSet<DeviceId>,
}

/// The drafts this device wrote that no back end has accepted, oldest first.
///
/// [`Outbox::batch`] signs the oldest drafts after the log's current head. When another device
/// writes first, the caller fetches and accepts the new entries, settles its submission, and
/// batches the remaining drafts after the new head.
///
/// An item whose scope is all enrolled devices and whose key is wrapped per device needs a wrap
/// for every device added before its entry. When the new entries include a device add, a draft
/// wrapped before it is stale: `batch` stops before it, and [`Outbox::stale`] lists it with the
/// devices it leaves out. The caller wraps the item key again with `wrap_to_scope`, keeps the new
/// records in its [`WrapStore`], and gives the draft their hash with [`Outbox::replace_wrap_set`].
/// A caller that keeps the outbox across restarts also keeps the item key of every pending draft
/// scoped to all enrolled devices and wrapped per device, stale or not, in the device's key store,
/// never beside the drafts
/// ([`ItemKey::to_bytes`](crate::ItemKey::to_bytes)), and restores it with
/// [`ItemKey::from_bytes`](crate::ItemKey::from_bytes).
///
/// A draft with a narrower scope is stale only when the store does not hold its wrap set. After a
/// restart, the caller puts the drafts' wrap sets that no narrowing deleted back into the store
/// before it calls `batch`.
///
/// Before the caller acts on a stale draft, it compares the draft's scope with the item's current
/// scope. When the item was narrowed after the draft was sealed, the caller does not wrap the
/// draft's item key again, which would give access to devices that the current scope leaves out,
/// and removes the draft with [`Outbox::discard_item`] once `batch` returns
/// [`OutboxError::StaleWraps`], which means that the draft is the oldest one held. That call
/// removes every held draft of the item, so the item's later drafts go with it: they carry counters
/// that follow the removed one, and without it
/// [`ItemVersions::apply`](crate::ItemVersions::apply) can refuse them on every device. The caller
/// seals those it still wants again, with the basis and counter of
/// [`ItemVersions::basis`](crate::ItemVersions::basis) and
/// [`ItemVersions::next_counter`](crate::ItemVersions::next_counter).
///
/// Before a send that may be interrupted, stage the signed batch with [`Self::stage_submission`].
/// Save its entries with the drafts before sending and restore them together after a restart.
/// Reconcile with [`Self::settle_submission`] against an updated log before batching again or
/// replacing that log with one restored from a checkpoint.
#[derive(Clone, Debug, Default)]
pub struct Outbox {
    drafts: VecDeque<EntryDraft>,
    submitted: Vec<Entry>,
    bytes: usize,
    limits: OutboxLimits,
}

impl Outbox {
    /// An empty outbox with `limits`.
    pub fn new(limits: OutboxLimits) -> Self {
        Self { drafts: VecDeque::new(), submitted: Vec::new(), bytes: 0, limits }
    }

    /// The number of drafts held.
    pub fn len(&self) -> usize {
        self.drafts.len()
    }

    /// Whether the outbox holds no draft.
    pub fn is_empty(&self) -> bool {
        self.drafts.is_empty()
    }

    /// The bytes held, counted as the length of the entries the drafts sign into.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The drafts held, oldest first.
    pub fn drafts(&self) -> impl ExactSizeIterator<Item = &EntryDraft> + '_ {
        self.drafts.iter()
    }

    /// The exact entries to persist with the drafts and use for retries.
    pub fn submission(&self) -> &[Entry] {
        &self.submitted
    }

    /// Records a signed batch made from this queue, or restores it with the saved drafts.
    pub fn stage_submission(&mut self, entries: Vec<Entry>) -> Result<(), OutboxError> {
        if !self.submitted.is_empty() {
            return Err(OutboxError::SubmissionPending);
        }
        if entries.first().is_none_or(|entry| entry.header().sequence == u64::MAX)
            || entries.len() > self.drafts.len()
            || entries.iter().zip(&self.drafts).any(|(entry, draft)| !draft.matches_entry(entry))
            || entries.windows(2).any(|pair| {
                let (prior, next) = (pair[0].header(), pair[1].header());
                next_sequence(prior.sequence) != Some(next.sequence)
                    || next.previous != pair[0].hash()
                    || next.device != prior.device
                    || next.vault != prior.vault
            })
        {
            return Err(OutboxError::InvalidSubmission);
        }
        self.submitted = entries;
        Ok(())
    }

    /// Acknowledges only entries proved by `log`. A different entry at the next sequence ends
    /// the submission. A missing entry before the log's head preserves the queue and requires
    /// replay of the older log before the caller can replace it with a checkpoint.
    pub fn settle_submission(&mut self, log: &Log) -> Result<SubmissionProgress, OutboxError> {
        let Some(first) = self.submitted.first() else { return Ok(SubmissionProgress::Idle) };
        if first.header().vault != log.vault() {
            return Err(OutboxError::OtherVault);
        }
        let mut accepted = 0;
        for entry in &self.submitted {
            let sequence = entry.header().sequence;
            let hash = entry.hash();
            match log.hash_at(sequence) {
                Some(held) if held == hash => accepted += 1,
                Some(_) => break,
                None if sequence < log.len() => return Ok(SubmissionProgress::ReplayRequired(Position { sequence, hash })),
                None => {
                    if let Some(position) = log.must_reach() {
                        return Err(OutboxError::LogBehind(position));
                    }
                    return Ok(SubmissionProgress::Waiting { accepted });
                }
            }
        }
        self.retire_prefix(accepted)?;
        self.submitted.clear();
        Ok(SubmissionProgress::Settled { accepted })
    }

    /// Adds `draft` after the drafts held, or refuses it when a bound would be passed.
    pub fn push(&mut self, draft: EntryDraft) -> Result<(), OutboxError> {
        let full = Err(OutboxError::Full { drafts: self.drafts.len(), bytes: self.bytes });
        if self.drafts.len() >= self.limits.max_drafts {
            return full;
        }
        match self.bytes.checked_add(draft.entry_len()) {
            Some(bytes) if bytes <= self.limits.max_bytes => {
                self.bytes = bytes;
                self.drafts.push_back(draft);
                Ok(())
            }
            _ => full,
        }
    }

    /// Signs the oldest drafts, within `limits`, as the entries that follow `log`'s head, written
    /// by `device` with `key`. The outbox keeps the drafts until they are acknowledged.
    ///
    /// `wraps` holds the wrap sets of the drafts' items. The batch ends before the first draft
    /// whose wraps are stale (see [`Outbox::stale`]); when that is the oldest draft, `batch`
    /// returns [`OutboxError::StaleWraps`].
    ///
    /// The batch also ends before the first device add, recovery key or delete that the log would
    /// refuse after the entries before it. When that is the oldest draft, `batch` returns
    /// [`OutboxError::Refused`], and the drafts after it go out once the caller has removed it with
    /// [`Outbox::discard_oldest`]. `batch` also returns [`OutboxError::Refused`] when `log` is
    /// empty and the oldest draft cannot be its first entry.
    ///
    /// A log that started from a checkpoint, or took a tombstone with one, can know of a later
    /// entry it has yet to reach. Until it does, `batch` returns [`OutboxError::LogBehind`],
    /// because entries signed after its head would fork the vault's chain.
    /// Supply current item state through [`Self::batch_with_item_states`] when sending deletes.
    pub fn batch(&self, log: &Log, wraps: &WrapStore, device: DeviceId, key: &SigningKey, limits: BatchLimits) -> Result<Vec<Entry>, OutboxError> {
        self.batch_with_item_states(log, wraps, device, key, limits, &BTreeMap::new())
    }

    /// Signs drafts after rechecking deletes against `items`, which the caller synchronizes to
    /// `log` before batching. When an earlier draft changes the same item, send those earlier
    /// drafts and apply their accepted entries before trying the delete again.
    pub fn batch_with_item_states(
        &self,
        log: &Log,
        wraps: &WrapStore,
        device: DeviceId,
        key: &SigningKey,
        limits: BatchLimits,
        items: &BTreeMap<ItemId, ItemVersions>,
    ) -> Result<Vec<Entry>, OutboxError> {
        if !self.submitted.is_empty() {
            return Err(OutboxError::SubmissionPending);
        }
        if let Some(position) = log.must_reach() {
            return Err(OutboxError::LogBehind(position));
        }
        if !log.may_sign(device, &key.verifying_key()) {
            return Err(OutboxError::NotEnrolled(device));
        }
        let (mut sequence, mut previous) = match log.head() {
            Some(head) => (next_sequence(head.sequence).ok_or(OutboxError::LogFull)?, head.hash),
            None => (0, EntryHash::ZERO),
        };
        let mut keys = log.keys().clone();
        let mut entries: Vec<Entry> = Vec::new();
        let mut bytes = 0usize;
        for draft in self.drafts.iter().take(limits.max_entries.max(1)) {
            let len = draft.entry_len();
            if !entries.is_empty() && bytes + len > limits.max_bytes {
                break;
            }
            if sequence == 0 && !may_open(log, draft) {
                return Err(OutboxError::Refused(LogError::BadFirstEntry));
            }
            if !missing_wraps(draft, keys.devices(), wraps).is_empty() {
                if entries.is_empty() {
                    return Err(OutboxError::StaleWraps(draft.item_id()));
                }
                break;
            }
            match keys.apply(sequence, draft) {
                Ok(()) => {}
                Err(reason) if entries.is_empty() => return Err(OutboxError::Refused(reason)),
                Err(_) => break,
            }
            if draft.kind() == EntryKind::Delete {
                let item = draft.item_id();
                if entries.iter().any(|entry| matches!(entry.header().kind, EntryKind::Item | EntryKind::Delete) && entry.header().item == item) {
                    break;
                }
                if items.get(&item).is_none_or(|tracker| tracker.item() != item || !tracker.can_delete(log, device)) {
                    if entries.is_empty() {
                        return Err(OutboxError::DeleteOutsideScope(item));
                    }
                    break;
                }
            }
            let entry = Entry::sign(log.vault(), sequence, previous, device, key, draft);
            previous = entry.hash();
            bytes += len;
            entries.push(entry);
            match next_sequence(sequence) {
                Some(next) => sequence = next,
                None => break,
            }
        }
        Ok(entries)
    }

    /// The held drafts, oldest first, whose item key is wrapped per device and whose wrap set in
    /// `wraps` leaves out a device of the item's scope. For a scope of all enrolled devices, those
    /// are the devices the vault will hold before the draft if the drafts are sent after `log`'s
    /// head: each one that `log` holds or that an earlier draft adds. A draft whose wrap set
    /// `wraps` does not hold leaves out every device of its scope.
    ///
    /// A draft that the log would refuse, with [`OutboxError::Refused`] from `batch`, is not
    /// listed, adds nothing and takes no sequence, because it does not go out before the drafts
    /// after it.
    pub fn stale(&self, log: &Log, wraps: &WrapStore) -> Vec<StaleDraft> {
        let mut keys = log.keys().clone();
        let mut sequence = log.len();
        let mut stale = Vec::new();
        for (index, draft) in self.drafts.iter().enumerate() {
            if sequence == 0 && !may_open(log, draft) {
                continue;
            }
            let missing = missing_wraps(draft, keys.devices(), wraps);
            if !missing.is_empty() {
                stale.push(StaleDraft { index, item: draft.item_id(), missing });
            }
            if keys.apply(sequence, draft).is_ok() {
                sequence = sequence.saturating_add(1);
            }
        }
        stale
    }

    /// Gives the item draft at `index` the wrap-set hash of its item key's new wraps, which
    /// [`WrapStore::insert`] returns. The draft keeps its place, its body and its length.
    pub fn replace_wrap_set(&mut self, index: usize, wrap_set: EntryHash) -> Result<(), OutboxError> {
        if index < self.submitted.len() {
            return Err(OutboxError::SubmissionPending);
        }
        let held = self.drafts.len();
        let draft = self.drafts.get_mut(index).ok_or(OutboxError::NoDraft { index, held })?;
        if draft.kind() != EntryKind::Item {
            return Err(OutboxError::NotAnItem(index));
        }
        draft.set_wrap_set(wrap_set);
        Ok(())
    }

    /// Removes the `count` oldest drafts, which a back end has accepted. Each accepted entry is
    /// acknowledged once: a second call for the same entries removes the drafts after them.
    /// For a staged submission, route every completion and retry through
    /// [`Self::settle_submission`], which identifies the accepted entries in the log.
    pub fn acknowledge(&mut self, count: usize) -> Result<(), OutboxError> {
        if !self.submitted.is_empty() {
            return Err(OutboxError::SubmissionPending);
        }
        self.retire_prefix(count)
    }

    fn retire_prefix(&mut self, count: usize) -> Result<(), OutboxError> {
        if count > self.drafts.len() {
            return Err(OutboxError::AcknowledgedTooMany { acknowledged: count, held: self.drafts.len() });
        }
        for draft in self.drafts.drain(..count) {
            self.bytes -= draft.entry_len();
        }
        Ok(())
    }

    /// Removes the oldest draft without sending it and returns it, for a device add, a recovery
    /// key or a delete that [`Outbox::batch`] refused. For an item version, use [`Outbox::discard_item`].
    /// Returns `None` while a submission is pending.
    pub fn discard_oldest(&mut self) -> Option<EntryDraft> {
        if !self.submitted.is_empty() {
            return None;
        }
        let draft = self.drafts.pop_front()?;
        self.bytes -= draft.entry_len();
        Some(draft)
    }

    /// Removes every held version of `item` without sending it and returns them, oldest first.
    /// The other drafts, a delete of the item included, keep their order. The caller acknowledges
    /// what a back end accepted of the last batch before this call, as before [`Outbox::batch`].
    /// Returns no drafts while a submission is pending.
    pub fn discard_item(&mut self, item: ItemId) -> Vec<EntryDraft> {
        if !self.submitted.is_empty() {
            return Vec::new();
        }
        let (removed, kept): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.drafts).into_iter().partition(|draft| draft.kind() == EntryKind::Item && draft.item_id() == item);
        self.drafts = kept.into();
        self.bytes -= removed.iter().map(EntryDraft::entry_len).sum::<usize>();
        removed
    }
}

fn next_sequence(sequence: u64) -> Option<u64> {
    // The log stores its length as a u64, so the last entry is at MAX - 1.
    sequence.checked_add(1).filter(|&next| next < u64::MAX)
}

/// Whether `draft` can be the first entry of `log`: the first device adding itself.
fn may_open(log: &Log, draft: &EntryDraft) -> bool {
    log.may_open_with(draft.added_keys().map(|(device, key, _)| (device, key)))
}

/// The devices that `draft` needs a wrap for and has none: empty unless the draft is an item whose
/// key is wrapped per device. An item scoped to all enrolled devices needs one for each of
/// `devices`, every device added before the draft's entry, and an item with a narrower scope needs
/// one for each device its scope names.
fn missing_wraps(draft: &EntryDraft, devices: impl Iterator<Item = DeviceId>, wraps: &WrapStore) -> BTreeSet<DeviceId> {
    if draft.kind() != EntryKind::Item {
        return BTreeSet::new();
    }
    let needed: BTreeSet<DeviceId> = match read_item_header(draft.body()) {
        Ok(header) if header.protection == Protection::Wrapped => match header.scope {
            Scope::AllDevices => devices.collect(),
            Scope::Devices(list) => list,
            Scope::ThisDevice(device) => BTreeSet::from([device]),
        },
        _ => return BTreeSet::new(),
    };
    let covered: BTreeSet<DeviceId> = wraps
        .wraps(draft.item_id(), draft.wrap_set())
        .iter()
        .filter_map(|w| match w.recipient() {
            Recipient::Device(d) => Some(d),
            Recipient::Recovery => None,
        })
        .collect();
    needed.difference(&covered).copied().collect()
}
