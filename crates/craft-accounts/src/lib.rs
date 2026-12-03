//! Per-account state for chat providers that any number of accounts sign in to.
//!
//! An app that sends model calls through several accounts of one or more providers keeps, for
//! each account, the limits the provider reported, the user's on or off switch, and whether this
//! device can use the account's login session. This crate holds that state and the rules that
//! combine it:
//!
//! - [`SyncedState`]: the account-wide facts (limit marks for the whole account and per meter,
//!   and the on or off switch), which every device that uses the account keeps a copy of.
//!   [`SyncedState::merge`] combines two copies. The merge is commutative, associative and
//!   idempotent, so devices that exchange copies in any order reach the same state.
//! - [`DeviceState`]: the facts about this device's sign-in, which never leave the device.
//! - [`AccountState`]: both, and whether the account can take a call now.
//! - [`IdentityKey`] and [`match_sign_in`]: which saved account a new sign-in belongs to.
//! - [`order`]: the order in which a call tries the accounts of a [`Binding`], in the ordered,
//!   balanced, single or pinned mode.
//!
//! The crate does no I/O and starts no threads. Every value is plain data that the caller owns,
//! and every function takes the current time as an argument, so a caller can drive it from any
//! clock, including a controllable one in tests.
//!
//! # Times
//!
//! Limit marks carry times on the provider's clock ([`Timestamp`], milliseconds since the Unix
//! epoch). Each mark also carries the time at which it was set, and each end record the time of
//! the event that ended it. A record with a later stamp replaces one with an earlier stamp, so a
//! reading that arrives late cannot undo a newer one, and an end that one device saw ends the mark
//! on every device.
//!
//! # Cost
//!
//! [`SyncedState::limit`] looks up each meter of the call in a sorted map and does not allocate.
//! Recording a limit for a meter the account has not seen before allocates one map entry; every
//! later record for that meter replaces the entry in place.

mod id;
mod identity;
mod order;
mod state;

pub use id::{AccountId, IdError, MAX_ID_LEN, MeterId, ProviderId};
pub use identity::{IdentityKey, KnownAccount, SignIn, SignInMatch, match_sign_in};
pub use order::{Binding, Order, Pick, Unavailable, order};
pub use state::{AccountState, BlockKind, DeviceState, Limit, LimitRecord, SyncedState, Timestamp, Toggle};
