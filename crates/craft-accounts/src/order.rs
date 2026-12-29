//! The order in which a call tries the accounts of a binding.

use std::collections::HashSet;
use std::fmt;

use crate::id::{AccountId, MeterId};
use crate::state::{AccountState, Limit, Timestamp};

/// The accounts a call may use for one provider, and how they are ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binding<'a> {
    /// The sticky account if it is available, then the other available accounts in list order,
    /// then the limited accounts by soonest reset.
    Ordered(&'a [AccountId]),
    /// The sticky account if it is available, then the available accounts by when each was last
    /// given to a new conversation on this device, then the limited accounts by soonest reset.
    /// An account never given counts as the oldest, and accounts with equal times keep list
    /// order.
    Balanced(&'a [AccountId]),
    /// Only the first account in the list.
    Single(&'a [AccountId]),
    /// Only this account, for example the one a project pins the provider to.
    Pinned(&'a AccountId),
}

/// Why a binding has no account that a call can be sent with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
    /// An [`Binding::Ordered`] or [`Binding::Balanced`] binding has no account that is on and
    /// that this device can call with, or a [`Binding::Single`] list is empty.
    NoAccount,
    /// The one account of a [`Binding::Single`] or [`Binding::Pinned`] binding has no state:
    /// it was removed, or never added.
    Missing,
    /// The one account is not signed in on this device.
    SignedOut,
    /// The one account's login session on this device needs a new sign-in.
    ReconnectNeeded,
    /// The one account is switched off.
    Off,
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoAccount => "no account of the binding can be used on this device",
            Self::Missing => "the account does not exist",
            Self::SignedOut => "the account is not signed in on this device",
            Self::ReconnectNeeded => "the account needs a new sign-in on this device",
            Self::Off => "the account is switched off",
        })
    }
}

impl std::error::Error for Unavailable {}

/// One account in an [`Order`], with the limit in effect for the call's meters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pick<'a> {
    /// The account.
    pub account: &'a AccountId,
    /// The limit in effect for the call's meters, or `None` when the account can take the call
    /// now.
    pub limit: Option<Limit>,
}

/// Where an account sorts: the group (sticky, available, limited), then the time that orders
/// the group, then the position in the binding's list. A time of `None` sorts before every
/// time, so an account never given to a conversation comes before one given at any time.
type Key = (u8, Option<i64>, usize);

const STICKY: u8 = 0;
const AVAILABLE: u8 = 1;
const LIMITED: u8 = 2;
const SMALL_BINDING_LIMIT: usize = 8;

/// The accounts of a binding in the order a call tries them.
///
/// Every account in it is on and can be called with on this device. Accounts that can take the
/// call now come first; accounts with a limit in effect follow, soonest reset first. A
/// [`Binding::Single`] or [`Binding::Pinned`] order holds its one account, with its limit if it
/// has one, so the caller can wait out a brief limit or report a lasting one with its reset time.
#[derive(Clone)]
pub struct Order<'a> {
    entries: OrderEntries<'a>,
}

#[derive(Clone)]
enum OrderEntries<'a> {
    Single(Entry<'a>),
    Many(Vec<Entry<'a>>),
}

impl fmt::Debug for Order<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Order").field("entries", &self.entries()).finish()
    }
}

/// One account of an [`Order`] with its sort key.
#[derive(Debug, Clone, Copy)]
struct Entry<'a> {
    key: Key,
    pick: Pick<'a>,
}

impl PartialEq for Order<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}

impl Eq for Order<'_> {}

impl<'a> Order<'a> {
    fn entries(&self) -> &[Entry<'a>] {
        match &self.entries {
            OrderEntries::Single(entry) => std::slice::from_ref(entry),
            OrderEntries::Many(entries) => entries,
        }
    }

    /// The accounts in order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = Pick<'a>> + '_ {
        self.entries().iter().map(|entry| entry.pick)
    }

    /// The account a call tries first.
    pub fn first(&self) -> Option<Pick<'a>> {
        self.entries().first().map(|entry| entry.pick)
    }

    /// The first account that can take the call now.
    pub fn first_available(&self) -> Option<&'a AccountId> {
        self.iter().find(|pick| pick.limit.is_none()).map(|pick| pick.account)
    }

    /// The number of accounts.
    pub fn len(&self) -> usize {
        self.entries().len()
    }

    /// Whether the order holds no account. [`order`] never returns an empty order.
    pub fn is_empty(&self) -> bool {
        self.entries().is_empty()
    }
}

/// Orders the accounts of `binding` for a call that draws on `meters` at `now`.
///
/// `state` returns an account's state, or `None` for an account that no longer exists. `sticky`
/// is the account the conversation used last, if any; it goes first in an
/// [`Binding::Ordered`] or [`Binding::Balanced`] order when it is in the list and available, and
/// the other bindings ignore it.
///
/// In [`Binding::Ordered`] and [`Binding::Balanced`] orders, an account that is off, not signed
/// in on this device, needs a new sign-in on this device or has no state is left out, and an
/// account listed more than once is taken at its first position and looked up once. When no
/// account is left, the result is [`Unavailable::NoAccount`]. A [`Binding::Single`] or
/// [`Binding::Pinned`] binding never falls back to another account: when its account cannot be
/// used on this device, the result says why. When more than one reason applies, the result is
/// the first of [`Unavailable::Missing`], [`Unavailable::SignedOut`],
/// [`Unavailable::ReconnectNeeded`] and [`Unavailable::Off`]. An empty [`Binding::Single`] list
/// gives [`Unavailable::NoAccount`].
///
/// Ties keep list order, so the result is the same for the same input. For a list of n accounts,
/// an ordered or balanced call allocates the result and, for a larger list, a set of the ids
/// already seen. Smaller lists check duplicates against their preceding entries. The call looks
/// up `state` once per distinct id, checks the meters once per usable account, and sorts those
/// accounts once: O(n log n) in all.
pub fn order<'a, 's>(
    binding: Binding<'a>,
    sticky: Option<&AccountId>,
    meters: &[MeterId],
    now: Timestamp,
    state: impl Fn(&AccountId) -> Option<&'s AccountState>,
) -> Result<Order<'a>, Unavailable> {
    let (list, balanced) = match binding {
        Binding::Ordered(list) => (list, false),
        Binding::Balanced(list) => (list, true),
        Binding::Single(list) => return list.first().ok_or(Unavailable::NoAccount).and_then(|id| one(id, meters, now, &state)),
        Binding::Pinned(id) => return one(id, meters, now, &state),
    };
    let mut entries: Vec<Entry<'a>> = Vec::with_capacity(list.len());
    let mut seen = (list.len() > SMALL_BINDING_LIMIT).then(|| HashSet::with_capacity(list.len()));
    for (index, account) in list.iter().enumerate() {
        let first = match &mut seen {
            Some(seen) => seen.insert(account),
            None => !list[..index].contains(account),
        };
        if !first {
            continue;
        }
        let Some(account_state) = state(account) else { continue };
        if !account_state.synced.enabled() || !account_state.device.can_call() {
            continue;
        }
        let limit = account_state.synced.limit(meters, now);
        let key = match limit {
            Some(limit) => (LIMITED, Some(limit.until.unix_millis()), index),
            None if sticky == Some(account) => (STICKY, None, index),
            None if balanced => (AVAILABLE, account_state.device.last_given().map(Timestamp::unix_millis), index),
            None => (AVAILABLE, None, index),
        };
        entries.push(Entry { key, pick: Pick { account, limit } });
    }
    if entries.is_empty() {
        return Err(Unavailable::NoAccount);
    }
    // The index makes every key distinct, so the unstable sort gives the same result as a stable
    // one without its buffer.
    entries.sort_unstable_by_key(|entry| entry.key);
    Ok(Order { entries: OrderEntries::Many(entries) })
}

/// The order of a binding with one account, or why that account cannot be used here.
fn one<'a, 's>(
    account: &'a AccountId,
    meters: &[MeterId],
    now: Timestamp,
    state: &impl Fn(&AccountId) -> Option<&'s AccountState>,
) -> Result<Order<'a>, Unavailable> {
    let account_state = state(account).ok_or(Unavailable::Missing)?;
    if !account_state.device.signed_in() {
        return Err(Unavailable::SignedOut);
    }
    if account_state.device.reauth_required() {
        return Err(Unavailable::ReconnectNeeded);
    }
    if !account_state.synced.enabled() {
        return Err(Unavailable::Off);
    }
    let limit = account_state.synced.limit(meters, now);
    let group = if limit.is_some() { LIMITED } else { AVAILABLE };
    let entry = Entry { key: (group, None, 0), pick: Pick { account, limit } };
    Ok(Order { entries: OrderEntries::Single(entry) })
}
