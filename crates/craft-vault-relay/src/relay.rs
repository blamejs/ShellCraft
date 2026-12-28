//! The relay's per-vault state machine.
//!
//! [`Relay::handle`] takes a request the service received (its route, its authorization header and
//! its body), checks it against the vault's device list, its clock and the device's stored request
//! counter, and carries it out on a [`RelayStore`]:
//!
//! | Endpoint | Body | What the relay does | Reply |
//! |----------|------|---------------------|-------|
//! | [`Endpoint::Append`] | 1 to [`MAX_BATCH`] entries ([`crate::frame`]) | checks every entry, then appends them in one transaction if the log's head is still the one they follow | the new head |
//! | [`Endpoint::Read`] | empty | reads the entries from position `after` on | at most [`MAX_READ_ENTRIES`] entries and [`MAX_READ_BYTES`] bytes |
//! | [`Endpoint::PublishHead`] | the device's signed head, at most [`MAX_HEAD_LEN`] bytes | replaces the device's head | none |
//! | [`Endpoint::Heads`] | empty | reads every device's head | the heads |
//! | [`Endpoint::Devices`] | empty | reads the device list | the devices and their keys |
//! | [`Endpoint::PutWrap`] | the item's key wraps, at most [`MAX_WRAPS_LEN`] bytes | replaces the item's wraps | none |
//! | [`Endpoint::GetWrap`] | empty | reads the item's wraps | the wraps |
//!
//! Object uploads and downloads are refused as [`RelayError::NotServed`].
//!
//! An appended entry must be signed by the device that sends the request, belong to the request's
//! vault, and follow the log's head, or the entry before it in the batch, by position and previous
//! hash. An entry that enrolls a device adds that device and its key to the device list in the same
//! transaction; a device already in the list, a key another device holds, a key that is not a
//! valid Ed25519 public key and a device past [`MAX_DEVICES`] are refused. The relay serves a device
//! list but signs nothing: clients take keys only from the device-add entries they verify
//! themselves.
//!
//! A request whose body is longer than [`crate::auth::MAX_BODY_LEN`] is refused before the relay
//! reads the vault. A request that names a vault the store does not hold, a device the vault has
//! not enrolled, or an enrolled device whose key its signature does not match is refused as
//! [`RelayError::UnknownDevice`], after one signature check in each case.
//!
//! # Thread model and costs
//!
//! A [`Relay`] holds no lock and no state of its own between calls. Each request awaits one store
//! call to read the vault's head and device list and one transaction to carry out its change or
//! store its counter; a read then awaits one more store call to fetch what it reads. Requests to
//! one vault may interleave at each of those awaits. The transactions keep the log a single
//! chain: an append whose head moved in between changes nothing and is refused with the current
//! head ([`RelayError::NotHead`]), or as a replay when the stored counter has reached its own
//! ([`AuthError::Replayed`]). A request costs one Ed25519 verification of its header and one
//! BLAKE3 hash of its body; an append adds one entry read and one Ed25519 verification per entry.

use std::fmt;

use ed25519_dalek::VerifyingKey;

use crate::auth::{AuthError, Authorization, Verifier, check_body_len};
use crate::entry::{EntryFormat, EntryView};
use crate::frame::{self, FrameError};
use crate::id::{DeviceId, VaultId};
use crate::route::{Endpoint, Route};
use crate::store::{AppendBatch, Clock, Commit, CounterStamp, DeviceRecord, LogHead, MAX_DEVICES, RelayStore, StoreError, VaultState};

/// The most entries one append request holds.
pub const MAX_BATCH: usize = 32;

/// The most entries one read reply holds.
pub const MAX_READ_ENTRIES: usize = 1_000;

/// The most bytes of entries one read reply holds, unless its first entry alone is longer.
pub const MAX_READ_BYTES: usize = 1 << 20;

/// The longest signed head a device publishes, in bytes.
pub const MAX_HEAD_LEN: usize = 512;

/// The longest key-wrap set of one item, in bytes.
pub const MAX_WRAPS_LEN: usize = 64 << 10;

/// What is wrong with an entry of an append, or with a vault's first entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryFault {
    /// The bytes are not an entry of the vault's format.
    Unreadable,
    /// The entry belongs to another vault.
    OtherVault,
    /// The entry does not follow the entry before it in the batch, or a first entry is not at
    /// position 0 after all zeros.
    NotNext,
    /// The entry is not signed by the device that sent the request, or a first entry is not signed
    /// by the device it enrolls.
    WrongDevice,
    /// The signature does not match the entry and its device's key.
    BadSignature,
    /// The entry enrolls a device that is already enrolled, or a first entry enrolls none.
    DeviceExists,
    /// The entry enrolls a key that is not an Ed25519 public key in its canonical encoding, or a
    /// key that is not in the prime-order subgroup (a key of small order, or a key with a part of
    /// small order added).
    BadKey,
    /// The entry enrolls a key that an enrolled device holds, or that an earlier entry of the
    /// batch enrolls.
    KeyInUse,
}

impl fmt::Display for EntryFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            EntryFault::Unreadable => "it is not an entry",
            EntryFault::OtherVault => "it belongs to another vault",
            EntryFault::NotNext => "it does not follow the entry before it",
            EntryFault::WrongDevice => "it is signed by another device",
            EntryFault::BadSignature => "its signature does not match",
            EntryFault::DeviceExists => "it enrolls a device that is already enrolled, or none",
            EntryFault::BadKey => "it enrolls a key that is not a prime-order Ed25519 public key",
            EntryFault::KeyInUse => "it enrolls a key another device holds",
        })
    }
}

/// Why the relay refused a request or a vault's creation. Nothing changed in the store, except
/// after [`RelayError::NotFound`], whose read stored the request's counter, and after
/// [`RelayError::Store`], where the store cannot say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayError {
    /// The authorization header is malformed, the body is too large, or a request signed by an
    /// enrolled device is stale or replayed.
    Auth(AuthError),
    /// The request is not signed by a device enrolled in the vault: the store holds no such vault,
    /// the vault has not enrolled the device the request names, or the signature does not match
    /// that device's key. The three are not told apart, and the relay checks a signature in each,
    /// so a request that its device did not sign learns nothing about which vaults exist or which
    /// devices they have enrolled.
    UnknownDevice,
    /// The body is not what the endpoint takes.
    BadBody,
    /// An entry of the append, counted from 0, is refused.
    BadEntry {
        /// The entry's place in the batch.
        index: usize,
        /// What is wrong with it.
        fault: EntryFault,
    },
    /// The append does not follow the log's head, which another append moved. The client reads
    /// the entries after the head it had and appends again.
    NotHead(LogHead),
    /// The append would enroll more than [`MAX_DEVICES`] devices.
    TooManyDevices,
    /// The vault exists already.
    Exists,
    /// The item has no stored key wraps. The relay stored the request's counter before it read
    /// the wraps, so the same request sent again is refused: as replayed while its time is within
    /// the allowed skew, and as stale after.
    NotFound,
    /// The relay does not serve this endpoint.
    NotServed,
    /// A store call failed.
    Store(StoreError),
}

impl RelayError {
    /// The HTTP status the service answers with.
    pub const fn status(&self) -> u16 {
        match self {
            RelayError::Auth(AuthError::BodyTooLarge { .. }) => 413,
            RelayError::Auth(_) | RelayError::UnknownDevice => 401,
            RelayError::BadBody | RelayError::BadEntry { .. } => 400,
            RelayError::NotHead(_) | RelayError::TooManyDevices | RelayError::Exists => 409,
            RelayError::NotFound => 404,
            RelayError::NotServed => 501,
            RelayError::Store(_) => 503,
        }
    }
}

impl fmt::Display for RelayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RelayError::Auth(error) => error.fmt(f),
            RelayError::UnknownDevice => f.write_str("the request is not signed by a device enrolled in the vault"),
            RelayError::BadBody => f.write_str("the body is not what the endpoint takes"),
            RelayError::BadEntry { index, fault } => write!(f, "entry {index} of the append is refused: {fault}"),
            RelayError::NotHead(head) => write!(f, "the append does not follow the log's head, which is at {} entries", head.len),
            RelayError::TooManyDevices => write!(f, "a vault holds at most {MAX_DEVICES} devices"),
            RelayError::Exists => f.write_str("the vault exists already"),
            RelayError::NotFound => f.write_str("the item has no stored key wraps"),
            RelayError::NotServed => f.write_str("the relay does not serve this endpoint"),
            RelayError::Store(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for RelayError {}

impl From<AuthError> for RelayError {
    fn from(error: AuthError) -> Self {
        RelayError::Auth(error)
    }
}

impl From<StoreError> for RelayError {
    fn from(error: StoreError) -> Self {
        RelayError::Store(error)
    }
}

impl From<FrameError> for RelayError {
    fn from(_: FrameError) -> Self {
        RelayError::BadBody
    }
}

/// What the relay answers a request it carried out with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// The entries are appended, and this is the log's new head.
    Appended(LogHead),
    /// The entries read, in log order, from the position the request named.
    Entries(Vec<Vec<u8>>),
    /// The latest signed head of each device that published one.
    Heads(Vec<(DeviceId, Vec<u8>)>),
    /// The vault's devices and their public keys.
    Devices(Vec<(DeviceId, [u8; 32])>),
    /// An item's key wraps.
    Wraps(Vec<u8>),
    /// The change is stored and there is nothing to send back.
    Stored,
}

impl Reply {
    /// The HTTP status the service answers with: 204 for [`Reply::Stored`], otherwise 200.
    pub const fn status(&self) -> u16 {
        match self {
            Reply::Stored => 204,
            _ => 200,
        }
    }

    /// The reply's body.
    ///
    /// - [`Reply::Appended`] sends the head's length as a big-endian `u64`, then its hash.
    /// - [`Reply::Entries`] sends a list of the entries ([`crate::frame`]).
    /// - [`Reply::Heads`] sends a list with one record per head: the device id, then the head.
    /// - [`Reply::Devices`] sends a list with one record per device: the device id, then its key.
    /// - [`Reply::Wraps`] sends the wraps as they were stored.
    /// - [`Reply::Stored`] sends an empty body.
    pub fn body(&self) -> Vec<u8> {
        match self {
            Reply::Appended(head) => [&head.len.to_be_bytes()[..], &head.hash].concat(),
            Reply::Entries(entries) => frame::join(entries.iter().map(Vec::as_slice)),
            Reply::Heads(heads) => {
                let mut out = Vec::new();
                for (device, head) in heads {
                    frame::push(&mut out, &[&device.as_bytes()[..], head].concat());
                }
                out
            }
            Reply::Devices(devices) => {
                let mut out = Vec::new();
                for (device, key) in devices {
                    frame::push(&mut out, &[&device.as_bytes()[..], key].concat());
                }
                out
            }
            Reply::Wraps(wraps) => wraps.clone(),
            Reply::Stored => Vec::new(),
        }
    }
}

/// A relay: its store, its clock, the format of its vaults' entries and the checks of its
/// requests' signatures.
#[derive(Clone, Debug)]
pub struct Relay<S, C, F> {
    store: S,
    clock: C,
    format: F,
    verifier: Verifier,
}

impl<S: RelayStore, C: Clock, F: EntryFormat> Relay<S, C, F> {
    /// A relay over `store` that reads the time from `clock`, entries with `format`, and checks
    /// requests with `verifier`.
    pub fn new(store: S, clock: C, format: F, verifier: Verifier) -> Self {
        Self { store, clock, format, verifier }
    }

    /// The relay's store.
    pub fn store(&self) -> &S {
        &self.store
    }

    /// The relay's clock.
    pub fn clock(&self) -> &C {
        &self.clock
    }

    /// Creates `vault` with its first entry, which must be at most [`frame::MAX_RECORD_LEN`]
    /// bytes, be at position 0 after all zeros, enroll the device that signed it, and be signed
    /// with the key it enrolls. Returns the log's head.
    ///
    /// This does not check who may create a vault; the service does that before it calls this.
    pub async fn create(&self, vault: VaultId, genesis: &[u8]) -> Result<LogHead, RelayError> {
        if genesis.len() > frame::MAX_RECORD_LEN {
            return Err(RelayError::BadBody);
        }
        let fault = |fault| RelayError::BadEntry { index: 0, fault };
        let view = self.format.read(genesis).ok_or(fault(EntryFault::Unreadable))?;
        if view.vault != vault {
            return Err(fault(EntryFault::OtherVault));
        }
        if view.position != 0 || view.previous != [0; 32] {
            return Err(fault(EntryFault::NotNext));
        }
        let (device, key) = view.added.ok_or(fault(EntryFault::DeviceExists))?;
        if device != view.device {
            return Err(fault(EntryFault::WrongDevice));
        }
        let public = enrollable(&key).ok_or(fault(EntryFault::BadKey))?;
        if !self.format.signed_by(genesis, &public) {
            return Err(fault(EntryFault::BadSignature));
        }
        let head = LogHead { len: 1, hash: view.hash };
        if self.store.create(vault, genesis, head, DeviceRecord { device, key, last_counter: 0 }).await? { Ok(head) } else { Err(RelayError::Exists) }
    }

    /// Checks and carries out a request for `route`, sent with the authorization header value
    /// `authorization` and `body`.
    pub async fn handle(&self, route: &Route, authorization: &str, body: &[u8]) -> Result<Reply, RelayError> {
        let auth = Authorization::parse(authorization)?;
        check_body_len(body.len())?;
        let state = self.store.state(route.vault).await?;
        let enrolled = state.as_ref().and_then(|state| {
            let record = state.devices.iter().find(|d| d.device == auth.device)?;
            Some((state, VerifyingKey::from_bytes(&record.key).ok()?, record.last_counter))
        });
        let now = self.clock.now();
        let Some((state, key, last_counter)) = enrolled else {
            // The request gets the same signature check as a request from an enrolled device,
            // against a fixed key.
            if let Ok(stand_in) = VerifyingKey::from_bytes(&STAND_IN_KEY) {
                let _ = self.verifier.check(route, body, &auth, &stand_in, now, 0);
            }
            return Err(RelayError::UnknownDevice);
        };
        self.verifier.check(route, body, &auth, &key, now, last_counter).map_err(|error| match error {
            AuthError::BadSignature => RelayError::UnknownDevice,
            error => RelayError::Auth(error),
        })?;
        let stamp = CounterStamp { device: auth.device, counter: auth.counter };
        let vault = route.vault;
        match route.endpoint {
            Endpoint::Append => self.append(vault, state, &key, stamp, body).await,
            Endpoint::PutObject(_) | Endpoint::GetObject(_) => Err(RelayError::NotServed),
            Endpoint::PublishHead => {
                let body = bounded(body, MAX_HEAD_LEN)?;
                settle(self.store.put_head(vault, stamp, body).await?, stamp)?;
                Ok(Reply::Stored)
            }
            Endpoint::PutWrap(item) => {
                let body = bounded(body, MAX_WRAPS_LEN)?;
                settle(self.store.put_wraps(vault, item, stamp, body).await?, stamp)?;
                Ok(Reply::Stored)
            }
            Endpoint::Read { .. } | Endpoint::Heads | Endpoint::Devices | Endpoint::GetWrap(_) => {
                if !body.is_empty() {
                    return Err(RelayError::BadBody);
                }
                settle(self.store.stamp(vault, stamp).await?, stamp)?;
                match route.endpoint {
                    Endpoint::Read { after } => Ok(Reply::Entries(self.store.entries(vault, after, MAX_READ_ENTRIES, MAX_READ_BYTES).await?)),
                    Endpoint::Heads => Ok(Reply::Heads(self.store.heads(vault).await?)),
                    Endpoint::GetWrap(item) => self.store.wraps(vault, item).await?.map(Reply::Wraps).ok_or(RelayError::NotFound),
                    _ => {
                        // Read again: a device add may have been stored since the first read.
                        let state = self.store.state(vault).await?.ok_or(RelayError::UnknownDevice)?;
                        Ok(Reply::Devices(state.devices.iter().map(|d| (d.device, d.key)).collect()))
                    }
                }
            }
        }
    }

    /// Checks the entries of an append against `state`, read before, and appends them if the
    /// log's head has not moved since.
    async fn append(&self, vault: VaultId, state: &VaultState, key: &VerifyingKey, stamp: CounterStamp, body: &[u8]) -> Result<Reply, RelayError> {
        let entries = frame::split(body, MAX_BATCH)?;
        if entries.is_empty() {
            return Err(RelayError::BadBody);
        }
        let mut head = state.head;
        let mut added: Vec<(DeviceId, [u8; 32])> = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            let fault = |fault| RelayError::BadEntry { index, fault };
            let view: EntryView = self.format.read(entry).ok_or(fault(EntryFault::Unreadable))?;
            if view.vault != vault {
                return Err(fault(EntryFault::OtherVault));
            }
            if view.position != head.len || view.previous != head.hash {
                // The first entry follows the head the client had; a later one follows the batch.
                return Err(if index == 0 { RelayError::NotHead(state.head) } else { fault(EntryFault::NotNext) });
            }
            if view.device != stamp.device {
                return Err(fault(EntryFault::WrongDevice));
            }
            if !self.format.signed_by(entry, key) {
                return Err(fault(EntryFault::BadSignature));
            }
            if let Some((device, new_key)) = view.added {
                if state.devices.iter().any(|d| d.device == device) || added.iter().any(|(d, _)| *d == device) {
                    return Err(fault(EntryFault::DeviceExists));
                }
                if enrollable(&new_key).is_none() {
                    return Err(fault(EntryFault::BadKey));
                }
                if state.devices.iter().any(|d| d.key == new_key) || added.iter().any(|(_, k)| *k == new_key) {
                    return Err(fault(EntryFault::KeyInUse));
                }
                if state.devices.len() + added.len() >= MAX_DEVICES {
                    return Err(RelayError::TooManyDevices);
                }
                added.push((device, new_key));
            }
            head = LogHead { len: head.len.checked_add(1).ok_or(fault(EntryFault::NotNext))?, hash: view.hash };
        }
        let batch = AppendBatch { expected: state.head, entries, head, added, counter: stamp };
        settle(self.store.append(vault, &batch).await?, stamp).map(|()| Reply::Appended(head))
    }
}

/// The key a request naming no enrolled device is checked against: the Ed25519 base point.
const STAND_IN_KEY: [u8; 32] = {
    let mut key = [0x66; 32];
    key[0] = 0x58;
    key
};

/// The key an entry enrolls: a point of the prime-order subgroup other than the identity, in its
/// canonical encoding. Two keys enroll the same point only when their bytes are equal, and no key
/// differs from an enrolled one by a point of small order.
fn enrollable(key: &[u8; 32]) -> Option<VerifyingKey> {
    let public = VerifyingKey::from_bytes(key).ok()?;
    let point = public.to_edwards();
    (!public.is_weak() && point.is_torsion_free() && point.compress().to_bytes() == *key).then_some(public)
}

/// A body of 1 to `max` bytes.
fn bounded(body: &[u8], max: usize) -> Result<&[u8], RelayError> {
    if (1..=max).contains(&body.len()) { Ok(body) } else { Err(RelayError::BadBody) }
}

/// The result of a transaction that stored `stamp`.
fn settle(commit: Commit, stamp: CounterStamp) -> Result<(), RelayError> {
    match commit {
        Commit::Done => Ok(()),
        Commit::Replayed { last } => Err(RelayError::Auth(AuthError::Replayed { counter: stamp.counter, last })),
        Commit::NoVault => Err(RelayError::UnknownDevice),
        Commit::NotHead(head) => Err(RelayError::NotHead(head)),
    }
}
