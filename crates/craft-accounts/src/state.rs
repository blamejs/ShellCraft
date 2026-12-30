//! Per-account state: limit marks, the on or off switch, and this device's sign-in.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::id::MeterId;

/// A point in time, in milliseconds since the Unix epoch.
///
/// Limit marks and their stamps are on the provider's clock (the server time of the reading or
/// error that set them); the caller converts its own clock with the offset it measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(i64);

impl Timestamp {
    /// The time `millis` milliseconds after the Unix epoch.
    pub const fn from_unix_millis(millis: i64) -> Self {
        Self(millis)
    }

    /// Milliseconds since the Unix epoch.
    pub const fn unix_millis(self) -> i64 {
        self.0
    }
}

/// What kind of limit a mark records, for the messages that explain it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockKind {
    /// Too many requests in a short time.
    Rate,
    /// The plan's usage allowance is spent.
    Usage,
}

impl BlockKind {
    /// The rank used to break ties between two marks with the same stamp and end time.
    fn rank(self) -> u8 {
        match self {
            Self::Rate => 0,
            Self::Usage => 1,
        }
    }
}

/// A limit in effect: the account, or one of its meters, cannot take calls until `until`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Limit {
    /// When the limit ends, in server time.
    pub until: Timestamp,
    /// What kind of limit it is.
    pub kind: BlockKind,
}

/// One limit record for the whole account or for one meter.
///
/// Of two records for the same target, the one with the later `stamp` wins. With equal stamps a
/// mark wins over an end, because an end counts only when its event came after the mark was set;
/// of two marks with equal stamps, the later `until` wins, then [`BlockKind::Usage`]. An expired
/// mark counts as a mark that wins over every mark with the same stamp and `until`. This is a
/// total order, so merging is the same in every order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LimitRecord {
    /// A limit until `until`, set by a reading or error at server time `stamp`.
    Mark {
        /// The server time of the reading or error that set the mark.
        stamp: Timestamp,
        /// When the limit ends, in server time.
        until: Timestamp,
        /// What kind of limit it is.
        kind: BlockKind,
    },
    /// The end of any earlier mark, from an event (an early reset, for example) at server time
    /// `stamp`.
    End {
        /// The server time of the event that ended the mark.
        stamp: Timestamp,
    },
    /// A mark whose time has passed, as [`SyncedState::prune`] leaves it. It puts no limit in
    /// effect at any time.
    Expired {
        /// The server time of the reading or error that set the mark.
        stamp: Timestamp,
        /// When the limit ended, in server time.
        until: Timestamp,
    },
}

impl LimitRecord {
    /// The server time at which the record was made.
    pub fn stamp(&self) -> Timestamp {
        match *self {
            Self::Mark { stamp, .. } | Self::End { stamp } | Self::Expired { stamp, .. } => stamp,
        }
    }

    /// The limit this record puts in effect at `now`: a mark whose `until` is later than `now`.
    pub fn limit_at(&self, now: Timestamp) -> Option<Limit> {
        match *self {
            Self::Mark { until, kind, .. } if until > now => Some(Limit { until, kind }),
            Self::Mark { .. } | Self::End { .. } | Self::Expired { .. } => None,
        }
    }

    /// The merge order described on the type.
    fn merge_cmp(&self, other: &Self) -> Ordering {
        let key = |r: &Self| match *r {
            Self::End { stamp } => (stamp, 0, Timestamp(i64::MIN), 0),
            Self::Mark { stamp, until, kind } => (stamp, 1, until, kind.rank()),
            // Above the rank of every kind.
            Self::Expired { stamp, until } => (stamp, 1, until, u8::MAX),
        };
        key(self).cmp(&key(other))
    }

    /// The record with a mark that ended at or before `now` replaced by [`Self::Expired`]. It wins
    /// over the mark it replaces and over every record that mark won over, so neither that mark
    /// nor an older one comes back when it arrives later from another device.
    fn pruned(self, now: Timestamp) -> Self {
        match self {
            Self::Mark { stamp, until, .. } if until <= now => Self::Expired { stamp, until },
            other => other,
        }
    }
}

/// Merges `incoming` into `slot`, keeping the winner. Returns whether `slot` changed.
fn merge_record(slot: &mut Option<LimitRecord>, incoming: LimitRecord) -> bool {
    match slot {
        Some(current) if current.merge_cmp(&incoming) != Ordering::Less => false,
        _ => {
            *slot = Some(incoming);
            true
        }
    }
}

/// Merges a meter record whose slot already exists.
fn merge_meter_record(current: &mut LimitRecord, incoming: LimitRecord) -> bool {
    if current.merge_cmp(&incoming) != Ordering::Less {
        return false;
    }
    *current = incoming;
    true
}

/// The later of two limits; with equal end times, [`BlockKind::Usage`].
fn later(a: Option<Limit>, b: Option<Limit>) -> Option<Limit> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if (b.until, b.kind.rank()) > (a.until, a.kind.rank()) { b } else { a }),
        (a, None) => a,
        (None, b) => b,
    }
}

/// The user's on or off switch for an account, with the position of the edit that set it.
///
/// Of two values, the one with the later `order` wins. With equal orders, off wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Toggle {
    /// Whether the account is on.
    pub on: bool,
    /// The position of the edit in the order of edits shared by every device, for example the
    /// position of the item that stores it in a synced log. A later edit has a larger value.
    pub order: u64,
}

impl Toggle {
    fn wins_over(&self, other: &Self) -> bool {
        (self.order, !self.on) > (other.order, !other.on)
    }
}

impl Default for Toggle {
    /// On, set by no edit.
    fn default() -> Self {
        Self { on: true, order: 0 }
    }
}

/// The account-wide state that every device using the account keeps a copy of.
///
/// The effective limit of a meter is the later of its own mark and the account's mark.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncedState {
    account: Option<LimitRecord>,
    meters: BTreeMap<MeterId, LimitRecord>,
    enabled: Toggle,
}

impl SyncedState {
    /// A state with no marks, switched on.
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a mark or end for the whole account. Returns whether the state changed: `false`
    /// when a record with a later stamp is already held, so the caller has nothing to save.
    pub fn record_account(&mut self, record: LimitRecord) -> bool {
        merge_record(&mut self.account, record)
    }

    /// Records a mark or end for one meter. Returns whether the state changed.
    pub fn record_meter(&mut self, meter: &MeterId, record: LimitRecord) -> bool {
        if let Some(current) = self.meters.get_mut(meter.as_str()) {
            return merge_meter_record(current, record);
        }
        self.meters.insert(meter.clone(), record);
        true
    }

    /// The record for the whole account.
    pub fn account_record(&self) -> Option<LimitRecord> {
        self.account
    }

    /// The record for each meter, in meter id order.
    pub fn meter_records(&self) -> impl Iterator<Item = (&MeterId, &LimitRecord)> {
        self.meters.iter()
    }

    /// The switch with the position of the edit that set it.
    pub fn toggle(&self) -> Toggle {
        self.enabled
    }

    /// Whether the account is on.
    pub fn enabled(&self) -> bool {
        self.enabled.on
    }

    /// Applies an edit of the switch. Returns whether the state changed.
    pub fn set_toggle(&mut self, toggle: Toggle) -> bool {
        if toggle.wins_over(&self.enabled) {
            self.enabled = toggle;
            true
        } else {
            false
        }
    }

    /// The limit in effect at `now` for a call that draws on `meters`: the latest of the
    /// account's mark and each of those meters' marks. Marks on other meters do not count, so an
    /// account can be limited for one model and usable for another.
    pub fn limit(&self, meters: &[MeterId], now: Timestamp) -> Option<Limit> {
        let account = self.account.and_then(|r| r.limit_at(now));
        meters.iter().filter_map(|m| self.meters.get(m.as_str())).fold(account, |acc, r| later(acc, r.limit_at(now)))
    }

    /// Merges another device's copy into this one. Returns whether this copy changed.
    ///
    /// Each record keeps the winner of its two sides; the switch keeps the later edit.
    pub fn merge(&mut self, other: &SyncedState) -> bool {
        let mut changed = false;
        if let Some(record) = other.account {
            changed |= self.record_account(record);
        }
        // Walk the shared sorted prefix directly, then look up or insert the remaining meters.
        let mut meters = other.meters.iter().peekable();
        for (meter, current) in &mut self.meters {
            let Some(&(incoming, record)) = meters.peek() else { break };
            if meter != incoming {
                break;
            }
            let _ = meters.next();
            changed |= merge_meter_record(current, *record);
        }
        for (meter, record) in meters {
            changed |= self.record_meter(meter, *record);
        }
        changed |= self.set_toggle(other.enabled);
        changed
    }

    /// Turns every mark that ended at or before `now` into [`LimitRecord::Expired`], so it is no
    /// longer stored as a limit and merging a copy that still holds the mark does not bring it
    /// back. Returns whether the state changed.
    pub fn prune(&mut self, now: Timestamp) -> bool {
        let mut changed = false;
        for record in self.account.iter_mut().chain(self.meters.values_mut()) {
            let pruned = record.pruned(now);
            if pruned != *record {
                *record = pruned;
                changed = true;
            }
        }
        changed
    }
}

/// The state that describes this device's sign-in to an account and never leaves the device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeviceState {
    signed_in: bool,
    reauth_required: bool,
    last_given: Option<Timestamp>,
}

impl DeviceState {
    /// A device that holds no login session for the account.
    pub fn new() -> Self {
        Self::default()
    }

    /// This device now holds a usable login session: from its own sign-in, or from a sign-in on
    /// another device whose session reached this one. Clears "reconnect needed".
    pub fn session_received(&mut self) {
        self.signed_in = true;
        self.reauth_required = false;
    }

    /// The provider refused to renew this device's login session: the account cannot be used
    /// here until it is signed in again.
    pub fn renewal_refused(&mut self) {
        self.reauth_required = true;
    }

    /// This device signed out of the account or was removed from the devices that share it.
    /// Clears the login session's flags and the time the account was last given to a
    /// conversation.
    pub fn signed_out(&mut self) {
        *self = Self::default();
    }

    /// Records that the account was given to a new conversation at `at`.
    pub fn given_at(&mut self, at: Timestamp) {
        self.last_given = Some(at);
    }

    /// Whether this device holds the account's login session.
    pub fn signed_in(&self) -> bool {
        self.signed_in
    }

    /// Whether this device's login session needs a new sign-in.
    pub fn reauth_required(&self) -> bool {
        self.reauth_required
    }

    /// When the account was last given to a new conversation on this device.
    pub fn last_given(&self) -> Option<Timestamp> {
        self.last_given
    }

    /// Whether this device can send calls with the account: it holds a login session that does
    /// not need a new sign-in.
    pub fn can_call(&self) -> bool {
        self.signed_in && !self.reauth_required
    }
}

/// An account's synced and device state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountState {
    /// The account-wide state.
    pub synced: SyncedState,
    /// This device's state.
    pub device: DeviceState,
}

impl AccountState {
    /// Whether the account can take a call that draws on `meters` at `now`: it is on, this device
    /// can call with it, and no limit is in effect for those meters.
    pub fn usable(&self, meters: &[MeterId], now: Timestamp) -> bool {
        self.synced.enabled() && self.device.can_call() && self.synced.limit(meters, now).is_none()
    }
}
