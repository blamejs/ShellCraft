//! The user's presence for secret items: grants to open one version, given for items that need no
//! presence, after the caller confirms the user's presence, or within an item's grace period.

use std::collections::BTreeMap;

use crate::entry::{Entry, EntryKind, ItemId, VaultId};
use crate::item::{Access, Class, Grant, ItemError, read_item_header};

/// How many items a [`PresenceGate`] keeps a grace period for, by default.
pub const GRACE_CAPACITY: usize = 256;

/// A grace period that a confirmation of the user's presence started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Window {
    /// When the user's presence was confirmed, by the caller's clock.
    confirmed_at: u64,
    /// When the period ends: the confirmation time plus the grace period the item had then.
    ends_at: u64,
}

/// Gives [`Grant`]s to open secret items by their [`Access`] rule, and keeps the grace periods
/// that confirmations of the user's presence start, one per item of each vault, so a gate shared
/// by several vaults never lets a confirmation for one vault's item open another's. It does no
/// I/O and reads no
/// clock: the caller asks for the user's presence (Touch ID, Windows Hello or a passphrase) and
/// passes the time in milliseconds by its own clock.
///
/// A grace period starts when the user's presence is confirmed for an item and is not extended by
/// using the item. It ends after the shorter of the grace period the item had when presence was
/// confirmed and the one of the version being opened, so a version that shortens the period or
/// needs presence on every use ends it, and one that lengthens it does not extend it. A time
/// before the confirmation ends it too, so moving the clock back does not keep it open.
///
/// The gate keeps at most its capacity of grace periods. Confirming presence for one more item
/// drops the period that ends first, which is one that has already ended when there is one; an
/// item that loses its period needs the user's presence again.
#[derive(Clone, Debug)]
pub struct PresenceGate {
    capacity: usize,
    windows: BTreeMap<(VaultId, ItemId), Window>,
}

impl Default for PresenceGate {
    fn default() -> Self {
        Self::new()
    }
}

impl PresenceGate {
    /// A gate that keeps grace periods for up to [`GRACE_CAPACITY`] items.
    pub fn new() -> Self {
        Self::with_capacity(GRACE_CAPACITY)
    }

    /// A gate that keeps grace periods for up to `capacity` items. With a capacity of 0, every
    /// use of a secret that needs presence asks for it.
    pub fn with_capacity(capacity: usize) -> Self {
        Self { capacity, windows: BTreeMap::new() }
    }

    /// A grant to open `entry` without asking for the user's presence: for a settings item, a
    /// secret item whose rule is [`Access::Unattended`], or a secret item within its grace period
    /// at `now_ms`. Otherwise it returns [`ItemError::PresenceNeeded`], and the caller asks for the
    /// user's presence and calls [`Self::confirm`]. A grace period found ended is dropped.
    pub fn admit(&mut self, entry: &Entry, now_ms: u64) -> Result<Grant, ItemError> {
        let class = class_of(entry)?;
        let item = (entry.header().vault, entry.header().item);
        let allowed = match class {
            Class::Settings | Class::Secret(Access::Unattended) => true,
            Class::Secret(Access::Presence) => false,
            Class::Secret(Access::Grace(ms)) => match self.windows.get(&item) {
                Some(w) if w.confirmed_at <= now_ms && now_ms < w.ends_at.min(w.confirmed_at.saturating_add(u64::from(ms))) => true,
                Some(w) => {
                    if now_ms < w.confirmed_at || now_ms >= w.ends_at {
                        self.windows.remove(&item);
                    }
                    false
                }
                None => false,
            },
        };
        if allowed { Ok(grant(entry)) } else { Err(ItemError::PresenceNeeded) }
    }

    /// A grant to open `entry`, which the caller gives only after it has confirmed the user's
    /// presence for this item at `now_ms`. For an item with [`Access::Grace`] it starts the item's
    /// grace period, replacing an earlier one. For an item that needs presence on every use it
    /// ends any grace period the item had.
    pub fn confirm(&mut self, entry: &Entry, now_ms: u64) -> Result<Grant, ItemError> {
        let class = class_of(entry)?;
        let item = (entry.header().vault, entry.header().item);
        match class {
            Class::Secret(Access::Grace(ms)) => {
                let window = Window { confirmed_at: now_ms, ends_at: now_ms.saturating_add(u64::from(ms)) };
                self.keep(item, window);
            }
            Class::Secret(Access::Presence) => {
                self.windows.remove(&item);
            }
            Class::Settings | Class::Secret(Access::Unattended) => {}
        }
        Ok(grant(entry))
    }

    /// Ends the grace period of `vault`'s `item`, and returns whether it had one.
    pub fn end(&mut self, vault: VaultId, item: ItemId) -> bool {
        self.windows.remove(&(vault, item)).is_some()
    }

    /// Ends every grace period, as the caller does when the vault locks, the device sleeps or the
    /// user changes.
    pub fn end_all(&mut self) {
        self.windows.clear();
    }

    /// The number of grace periods kept, ended ones not yet dropped included.
    pub fn len(&self) -> usize {
        self.windows.len()
    }

    /// Whether the gate keeps no grace period.
    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    fn keep(&mut self, item: (VaultId, ItemId), window: Window) {
        if self.capacity == 0 {
            return;
        }
        if !self.windows.contains_key(&item) {
            while self.windows.len() >= self.capacity {
                let Some(first) = self.windows.iter().min_by_key(|(_, w)| w.ends_at).map(|(&i, _)| i) else {
                    break;
                };
                self.windows.remove(&first);
            }
        }
        self.windows.insert(item, window);
    }
}

fn class_of(entry: &Entry) -> Result<Class, ItemError> {
    if entry.header().kind != EntryKind::Item {
        return Err(ItemError::NotAnItem);
    }
    read_item_header(entry.body()).map(|h| h.class).map_err(ItemError::Decode)
}

fn grant(entry: &Entry) -> Grant {
    Grant { entry: entry.hash() }
}
