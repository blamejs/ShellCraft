//! The user's presence for secret items: grants to open one version, given for items that need no
//! presence, after the caller confirms the user's presence, or within an item's grace period.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use crate::entry::{Entry, ItemId, VaultId};
use crate::item::{Access, Class, Grant, ItemError, check_held, read_item_header};
use crate::log::Log;
use crate::merge::VersionId;

/// How many items a [`PresenceGate`] keeps a record for, by default.
pub const GRACE_CAPACITY: usize = 256;

/// What a gate keeps for one item of one vault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    /// The newest version of the item the gate has been given: the higher counter, with ties
    /// broken by the lower device id.
    newest: VersionId,
    /// The item's grace period, while one runs.
    period: Option<Period>,
}

/// A grace period that a confirmation of the user's presence started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Period {
    /// When the user's presence was confirmed, by the caller's clock.
    confirmed_at: u64,
    /// When the period ends: the confirmation time plus the shortest grace period of the
    /// versions given to the gate since then.
    ends_at: u64,
}

impl Period {
    /// Whether the period runs at `now_ms`: not before the confirmation and before its end.
    fn runs(&self, now_ms: u64) -> bool {
        self.confirmed_at <= now_ms && now_ms < self.ends_at
    }
}

impl Seen {
    /// The order in which a full gate drops records at `now_ms`: records whose period has ended,
    /// the earliest end first, then records without a period, then the running period that ends
    /// first.
    fn rank(&self, now_ms: u64) -> (u8, u64) {
        match self.period {
            Some(p) if p.runs(now_ms) => (2, p.ends_at),
            Some(p) => (0, p.ends_at),
            None => (1, 0),
        }
    }
}

/// Gives [`Grant`]s to open secret items by their [`Access`] rule. For each item of each vault it
/// keeps the newest version it has recorded and the grace period that a confirmation of the
/// user's presence started, so a gate shared by several vaults never lets a confirmation for one
/// vault's item open another's. It does no I/O and reads no clock: the caller asks for the user's
/// presence (Touch ID, Windows Hello or a passphrase) and passes the time in milliseconds by its
/// own clock.
///
/// A version is newer than another when its counter is higher or, with equal counters, its device
/// id is lower, as in [`crate::ItemVersions::current`]. The same device id and counter name the
/// same version.
///
/// A grace period starts when the user's presence is confirmed for an item and is not extended by
/// using the item. The rule of each newer version applies to the period from then on: a version
/// with a shorter grace period shortens it, a version given after its own shorter period has
/// passed ends it, a version that needs presence on every use ends it, and a version with a longer
/// grace period does not extend it. A version that needs presence and is older than the recorded
/// version opens only after a confirmation of the user's presence, which starts no period.
/// An admission at a time before the confirmation or at or after the period's end ends the period
/// before the version is checked, so even an older version ends it when the clock moves back.
///
/// The gate keeps records for at most its capacity of items. Admission records a secret that
/// needs presence even before its first confirmation, with no period. A full gate drops records in
/// this order, by the time of the admission or confirmation: records whose period has ended, the
/// earliest end first, then records without a period, then the running period that ends first.
/// Admission never drops a running period; if every record has one, it keeps no record for the
/// new item. Losing a record also loses its version history and grace period. With a capacity of
/// 0, the gate keeps nothing.
///
/// A [`Grant`] is not bound to a time. The caller opens the entry as soon as it has the grant, and
/// asks again for a later use.
#[derive(Clone, Debug)]
pub struct PresenceGate {
    capacity: usize,
    items: BTreeMap<(VaultId, ItemId), Seen>,
}

impl Default for PresenceGate {
    fn default() -> Self {
        Self::new()
    }
}

impl PresenceGate {
    /// A gate that keeps records for up to [`GRACE_CAPACITY`] items.
    pub fn new() -> Self {
        Self::with_capacity(GRACE_CAPACITY)
    }

    /// A gate that keeps records for up to `capacity` items. With a capacity of 0, every use of a
    /// secret that needs presence asks for it.
    pub fn with_capacity(capacity: usize) -> Self {
        Self { capacity, items: BTreeMap::new() }
    }

    /// A grant to open `entry` without asking for the user's presence: for a settings item, a
    /// secret item whose rule is [`Access::Unattended`], or a secret item within its grace period
    /// at `now_ms` that is not older than the item's recorded version. Otherwise it returns
    /// [`ItemError::PresenceNeeded`], and the caller asks for the user's presence and calls
    /// [`Self::confirm`]. A newer version's rule applies to the item's period from then on. A time
    /// before the confirmation or at or after the period's end ends the period before an older
    /// version is refused. For an item without a record, a secret that needs presence gets a record
    /// with no period: in a full gate, a record whose period has ended at `now_ms` or a record
    /// without a period is dropped to make room. If every record has a running period, or the
    /// capacity is 0, nothing is added. Settings and unattended secrets get no new record.
    /// An entry that `log` does not hold is refused as [`ItemError::NotInLog`], and the gate
    /// records nothing for it.
    pub fn admit(&mut self, log: &Log, entry: &Entry, now_ms: u64) -> Result<Grant, ItemError> {
        let class = class_of(log, entry)?;
        let version = VersionId::of(entry);
        let unattended = matches!(class, Class::Settings | Class::Secret(Access::Unattended));
        let item = (entry.header().vault, entry.header().item);
        let Some(seen) = self.items.get_mut(&item) else {
            if !unattended && self.capacity != 0 {
                if self.items.len() >= self.capacity {
                    let first = self.items.iter().map(|(i, s)| (s.rank(now_ms), i)).min_by_key(|&(rank, _)| rank);
                    let Some((_, &first)) = first.filter(|&((tier, _), _)| tier < 2) else {
                        return Err(ItemError::PresenceNeeded);
                    };
                    self.items.remove(&first);
                }
                self.items.insert(item, Seen { newest: version, period: None });
            }
            return if unattended { Ok(grant(entry)) } else { Err(ItemError::PresenceNeeded) };
        };
        seen.period = seen.period.filter(|p| p.runs(now_ms));
        if newer(seen.newest, version) {
            return if unattended { Ok(grant(entry)) } else { Err(ItemError::PresenceNeeded) };
        }
        seen.newest = version;
        if let Some(period) = seen.period {
            let ends_at = match class {
                Class::Secret(Access::Presence) => period.confirmed_at,
                Class::Secret(Access::Grace(ms)) => period.ends_at.min(period.confirmed_at.saturating_add(u64::from(ms))),
                Class::Settings | Class::Secret(Access::Unattended) => period.ends_at,
            };
            seen.period = (period.confirmed_at <= now_ms && now_ms < ends_at).then_some(Period { ends_at, ..period });
        }
        let allowed = match class {
            Class::Settings | Class::Secret(Access::Unattended) => true,
            Class::Secret(Access::Presence) => false,
            Class::Secret(Access::Grace(_)) => seen.period.is_some(),
        };
        if allowed { Ok(grant(entry)) } else { Err(ItemError::PresenceNeeded) }
    }

    /// A grant to open `entry`, which the caller gives only after it has confirmed the user's
    /// presence for this item at `now_ms`. For a version not older than the recorded one, it
    /// records a secret that needs presence; for an item with [`Access::Grace`] it also starts
    /// the item's grace period, replacing an earlier one, and for an item that needs presence on
    /// every use it ends any grace period the item had. A confirmation for an older version starts
    /// no period and leaves the item's record as it was. Settings and unattended secrets update
    /// only an existing record, keeping its period. A new record in a full gate drops a record in
    /// the order the gate describes, at `now_ms`. With a capacity of 0,
    /// nothing is kept; the grant still opens this entry once. An entry that `log` does not hold
    /// is refused as [`ItemError::NotInLog`], and the gate records nothing for it.
    pub fn confirm(&mut self, log: &Log, entry: &Entry, now_ms: u64) -> Result<Grant, ItemError> {
        let class = class_of(log, entry)?;
        let version = VersionId::of(entry);
        let item = (entry.header().vault, entry.header().item);
        let known = self.items.get(&item).copied();
        if known.is_some_and(|seen| newer(seen.newest, version)) {
            return Ok(grant(entry));
        }
        match class {
            Class::Secret(Access::Grace(ms)) => {
                let period = Period { confirmed_at: now_ms, ends_at: now_ms.saturating_add(u64::from(ms)) };
                self.keep(item, Seen { newest: version, period: Some(period) }, now_ms);
            }
            Class::Secret(Access::Presence) => self.keep(item, Seen { newest: version, period: None }, now_ms),
            Class::Settings | Class::Secret(Access::Unattended) => {
                if let Some(seen) = known {
                    self.keep(item, Seen { newest: version, ..seen }, now_ms);
                }
            }
        }
        Ok(grant(entry))
    }

    /// Ends the grace period of `vault`'s `item` and drops the gate's record of the item, and
    /// returns whether that record held a period. The call takes no time, so it also returns
    /// `true` for a period whose end has passed since the item was last given to the gate.
    pub fn end(&mut self, vault: VaultId, item: ItemId) -> bool {
        self.items.remove(&(vault, item)).is_some_and(|seen| seen.period.is_some())
    }

    /// Ends every grace period and drops every record, as the caller does when the vault locks,
    /// the device sleeps or the user changes.
    pub fn end_all(&mut self) {
        self.items.clear();
    }

    /// The number of items the gate keeps a record for, with or without a running period.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the gate keeps no record.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn keep(&mut self, item: (VaultId, ItemId), seen: Seen, now_ms: u64) {
        if self.capacity == 0 {
            return;
        }
        if !self.items.contains_key(&item) {
            while self.items.len() >= self.capacity {
                let Some(first) = self.items.iter().min_by_key(|(_, s)| s.rank(now_ms)).map(|(&i, _)| i) else {
                    break;
                };
                self.items.remove(&first);
            }
        }
        self.items.insert(item, seen);
    }
}

/// Whether `a` comes before `b` in the current-version order.
fn newer(a: VersionId, b: VersionId) -> bool {
    (a.counter, Reverse(a.device)) > (b.counter, Reverse(b.device))
}

/// The class of `entry`, an item entry that `log` holds.
fn class_of(log: &Log, entry: &Entry) -> Result<Class, ItemError> {
    check_held(log, entry)?;
    read_item_header(entry.body()).map(|h| h.class).map_err(ItemError::Decode)
}

fn grant(entry: &Entry) -> Grant {
    Grant { entry: entry.hash() }
}
