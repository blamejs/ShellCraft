//! Signed heads: each device's statement of the last entry it holds, and the checks that compare
//! them with the local log and with what a back end shows.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

use crate::codec::{DecodeError, Reader};
use crate::entry::{DeviceId, EntryHash, FORMAT_VERSION, SIGNATURE_LEN, VaultId};
use crate::log::{Comparison, Log, Position};

/// The length of a signed head in bytes.
pub const HEAD_LEN: usize = 2 + 16 + 16 + 8 + 32 + 8 + SIGNATURE_LEN;

/// How old another device's head may be and still confirm this device's view: 24 hours.
pub const FRESH_HEAD_MS: u64 = 24 * 60 * 60 * 1000;

/// How far ahead of this device's clock a head's time may be and still count as fresh: 5
/// minutes. A head stamped later than that is from a device whose clock is wrong, and does not
/// confirm anything.
pub const FUTURE_SKEW_MS: u64 = 5 * 60 * 1000;

/// How many heads stamped more than [`FUTURE_SKEW_MS`] ahead a [`HeadBook`] stores for one
/// device beside its kept head. Past this count it drops the one with the earliest time.
pub const MAX_DEFERRED_HEADS: usize = 16;

const HEAD_SIGNATURE_CONTEXT: &[u8] = b"craft-vault head signature v1\0";
const SIGNED_LEN: usize = HEAD_LEN - SIGNATURE_LEN;

/// A device's signed statement that its log ends at an entry, made at a time by its clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignedHead {
    vault: VaultId,
    device: DeviceId,
    position: Position,
    time_ms: u64,
    signature: [u8; SIGNATURE_LEN],
}

impl SignedHead {
    /// `device`'s head at `position` in `vault`, made at `time_ms` and signed with `key`.
    pub fn sign(vault: VaultId, device: DeviceId, position: Position, time_ms: u64, key: &SigningKey) -> Self {
        let mut head = Self { vault, device, position, time_ms, signature: [0; SIGNATURE_LEN] };
        head.signature = key.sign(&head.signed_message()).to_bytes();
        head
    }

    /// The vault.
    pub fn vault(&self) -> VaultId {
        self.vault
    }

    /// The device that signed the head.
    pub fn device(&self) -> DeviceId {
        self.device
    }

    /// The last entry the device held.
    pub fn position(&self) -> Position {
        self.position
    }

    /// When the device signed the head, in milliseconds since the Unix epoch, by its clock.
    pub fn time_ms(&self) -> u64 {
        self.time_ms
    }

    fn signed_fields(&self) -> [u8; SIGNED_LEN] {
        let mut out = [0u8; SIGNED_LEN];
        let mut at = 0;
        let mut put = |bytes: &[u8]| {
            out[at..at + bytes.len()].copy_from_slice(bytes);
            at += bytes.len();
        };
        put(&FORMAT_VERSION.to_be_bytes());
        put(&self.vault.0);
        put(&self.device.0);
        put(&self.position.sequence.to_be_bytes());
        put(&self.position.hash.0);
        put(&self.time_ms.to_be_bytes());
        out
    }

    fn signed_message(&self) -> Vec<u8> {
        let mut message = Vec::with_capacity(HEAD_SIGNATURE_CONTEXT.len() + SIGNED_LEN);
        message.extend_from_slice(HEAD_SIGNATURE_CONTEXT);
        message.extend_from_slice(&self.signed_fields());
        message
    }

    /// Whether `key` made the head's signature, under the strict rules of
    /// `VerifyingKey::verify_strict`.
    pub fn signed_by(&self, key: &VerifyingKey) -> bool {
        key.verify_strict(&self.signed_message(), &Signature::from_bytes(&self.signature)).is_ok()
    }

    /// The head's byte form, [`HEAD_LEN`] bytes.
    pub fn to_bytes(&self) -> [u8; HEAD_LEN] {
        let mut out = [0u8; HEAD_LEN];
        out[..SIGNED_LEN].copy_from_slice(&self.signed_fields());
        out[SIGNED_LEN..].copy_from_slice(&self.signature);
        out
    }

    /// Reads a head written by [`Self::to_bytes`]. The signature is not checked here;
    /// [`HeadBook::record`] checks it against the device's key in the log.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(bytes);
        let version = r.u16()?;
        if version != FORMAT_VERSION {
            return Err(DecodeError::UnsupportedVersion(version));
        }
        let vault = VaultId(r.array()?);
        let device = DeviceId(r.array()?);
        let sequence = r.u64()?;
        let hash = EntryHash(r.array()?);
        let time_ms = r.u64()?;
        let signature = r.array()?;
        r.finish()?;
        Ok(Self { vault, device, position: Position { sequence, hash }, time_ms, signature })
    }
}

/// What [`HeadBook::record`] did with a head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recorded {
    /// The head is the newest from its device and replaced the one kept before.
    Kept,
    /// The device's kept head is as new or newer, so this one was set aside.
    Older,
}

/// Why [`HeadBook::record`] refused a head. The book never stores a refused head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadError {
    /// The head, or the log it is checked against, belongs to another vault than the book's.
    WrongVault,
    /// The head is signed by a device the log has no verified device-add entry for. Fetching
    /// the log further may add it.
    UnknownDevice(DeviceId),
    /// The signature does not verify against the device's key.
    BadSignature,
    /// One of the device's heads names an earlier entry than the other but has the later time:
    /// the device's own log went back.
    WentBack(DeviceId),
    /// The head names another entry at the same sequence as the device's kept head: the device
    /// signed two different logs.
    Conflict(DeviceId),
}

impl fmt::Display for HeadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongVault => f.write_str("the head belongs to another vault"),
            Self::UnknownDevice(_) => f.write_str("the head is signed by a device that is not in the vault"),
            Self::BadSignature => f.write_str("the head's signature does not verify"),
            Self::WentBack(_) => f.write_str("a device's newer head names an earlier entry than its older head"),
            Self::Conflict(_) => f.write_str("a device signed heads that name two different entries at one sequence"),
        }
    }
}

impl std::error::Error for HeadError {}

/// Whether another device has confirmed this device's view of the log recently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewCheck {
    /// Another device's head, made less than the allowed age ago, names an entry this log holds
    /// with the same hash. The entry may be any entry of this log, not only its head: the other
    /// device holds the same entries up to it, and entries this device appended after it are not
    /// confirmed by that head.
    Confirmed {
        /// The device whose head confirms the view.
        device: DeviceId,
        /// The head's age in milliseconds, 0 when its time is ahead of this device's clock.
        age_ms: u64,
    },
    /// No other device's head confirms the view. Changes of trust wait, or go ahead with the
    /// user's presence after they see the newest head's age.
    Unconfirmed {
        /// The age of the newest head from another device in milliseconds, or `None` when no
        /// other device's head has been recorded or every one is stamped ahead of the allowed
        /// clock skew.
        newest_age_ms: Option<u64>,
    },
    /// The vault holds only this device, so no other device's head can confirm the view; only
    /// the back ends' heads are compared. An empty log, which has no device yet, is
    /// [`ViewCheck::Unconfirmed`].
    SingleDevice,
}

/// What [`HeadBook::report`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadReport {
    /// Other devices whose head names an entry this log holds with a different hash.
    pub forked: Vec<DeviceId>,
    /// Other devices whose head is past this log's head; their entries can be fetched.
    pub ahead: Vec<DeviceId>,
    /// Other devices whose head is past the head a back end shows, so that back end is
    /// withholding entries.
    pub withheld_from: Vec<DeviceId>,
    /// How the back end's head relates to this log, when one was given. [`Comparison::Behind`]
    /// and [`Comparison::Forked`] mean the back end shows an old or a different log.
    pub back_end: Option<Comparison>,
    /// Whether another device has confirmed this device's view.
    pub view: ViewCheck,
}

/// The newest verified head from each device of one vault.
#[derive(Clone, Debug)]
pub struct HeadBook {
    vault: VaultId,
    heads: BTreeMap<DeviceId, SignedHead>,
    /// A device's heads of the same entry as its kept head that arrived stamped more than
    /// [`FUTURE_SKEW_MS`] ahead while the kept head's time was within the allowed skew, by
    /// time, at most [`MAX_DEFERRED_HEADS`] per device.
    later: BTreeMap<DeviceId, BTreeMap<u64, SignedHead>>,
}

impl HeadBook {
    /// An empty book for `vault`.
    pub fn new(vault: VaultId) -> Self {
        Self { vault, heads: BTreeMap::new(), later: BTreeMap::new() }
    }

    /// The vault.
    pub fn vault(&self) -> VaultId {
        self.vault
    }

    /// The kept head of `device`.
    pub fn get(&self, device: DeviceId) -> Option<&SignedHead> {
        self.heads.get(&device)
    }

    /// Checks `head` against the device's key in `log` and keeps it when it is the device's
    /// newest, at `now_ms` by this device's clock.
    ///
    /// Of two heads of one device that name different sequences, the one that names the earlier
    /// entry must not have the later time, in whichever order they arrive: when it does, the
    /// head is refused as [`HeadError::WentBack`]. The check is skipped when that later time is
    /// more than [`FUTURE_SKEW_MS`] ahead of `now_ms`, since a clock that ran ahead says nothing
    /// about the order. A head that names a later entry than the kept one replaces it. A head
    /// that names the same entry replaces it when its time is later, or when the kept head's time
    /// is more than [`FUTURE_SKEW_MS`] ahead of `now_ms`, so a device that corrects a clock that
    /// ran ahead can confirm views again. The book stores heads stamped that far ahead beside
    /// a kept head of the same entry whose time is within the allowed skew, up to
    /// [`MAX_DEFERRED_HEADS`] per device, in whichever order they arrive. Each one counts once it
    /// is at most [`FUTURE_SKEW_MS`] ahead of this device's clock, and the latest one that counts
    /// replaces an older kept head at the next call.
    pub fn record(&mut self, log: &Log, head: SignedHead, now_ms: u64) -> Result<Recorded, HeadError> {
        if head.vault != self.vault || log.vault() != self.vault {
            return Err(HeadError::WrongVault);
        }
        let key = log.device_key(head.device).ok_or(HeadError::UnknownDevice(head.device))?;
        if !head.signed_by(key) {
            return Err(HeadError::BadSignature);
        }
        if let Some(kept) = self.heads.get_mut(&head.device) {
            let from_future = |h: &SignedHead| h.time_ms > now_ms.saturating_add(FUTURE_SKEW_MS);
            if let Some(deferred) = self.later.get_mut(&head.device)
                && let Some(time) = deferred.values().rev().find(|later| !from_future(later)).map(|later| later.time_ms)
                && time > kept.time_ms
            {
                let mut rest = deferred.split_off(&time);
                if let Some(later) = rest.remove(&time) {
                    *kept = later;
                }
                *deferred = rest;
            }
            let kept = &*kept;
            let order = head.position.sequence.cmp(&kept.position.sequence);
            let (lower, higher) = match order {
                Ordering::Less => (&head, kept),
                Ordering::Equal | Ordering::Greater => (kept, &head),
            };
            match order {
                Ordering::Equal if head.position.hash != kept.position.hash => return Err(HeadError::Conflict(head.device)),
                Ordering::Equal if head.time_ms <= kept.time_ms && !from_future(kept) => return Ok(Recorded::Older),
                Ordering::Equal if from_future(&head) && !from_future(kept) => {
                    let deferred = self.later.entry(head.device).or_default();
                    deferred.entry(head.time_ms).or_insert(head);
                    if deferred.len() > MAX_DEFERRED_HEADS {
                        deferred.pop_first();
                    }
                    return Ok(Recorded::Older);
                }
                Ordering::Equal => {}
                Ordering::Less | Ordering::Greater if lower.time_ms > higher.time_ms && !from_future(lower) => {
                    return Err(HeadError::WentBack(head.device));
                }
                Ordering::Less => return Ok(Recorded::Older),
                Ordering::Greater => {}
            }
        }
        if let Some(deferred) = self.later.get_mut(&head.device) {
            deferred.retain(|_, later| later.position == head.position && later.time_ms > head.time_ms);
            if deferred.is_empty() {
                self.later.remove(&head.device);
            }
        }
        self.heads.insert(head.device, head);
        Ok(Recorded::Kept)
    }

    /// Compares the kept heads of devices other than `own` with `log` and with `back_end`, the
    /// head a back end shows (`None` when none was asked, `Some(None)` for an empty log there),
    /// at `now_ms` by this device's clock. A head confirms the view when it is less than
    /// `max_age_ms` old, at most [`FUTURE_SKEW_MS`] ahead of `now_ms`, and names an entry `log`
    /// holds with the same hash. A `log` of another vault than the book's is compared with no
    /// kept head.
    pub fn report(&self, log: &Log, own: DeviceId, back_end: Option<Option<Position>>, now_ms: u64, max_age_ms: u64) -> HeadReport {
        let mut report = HeadReport {
            forked: Vec::new(),
            ahead: Vec::new(),
            withheld_from: Vec::new(),
            back_end: back_end.map(|b| log.compare(b)),
            view: ViewCheck::Unconfirmed { newest_age_ms: None },
        };
        let mut confirmed: Option<(DeviceId, u64)> = None;
        let mut newest: Option<u64> = None;
        let same_vault = log.vault() == self.vault;
        for head in self.heads.values().filter(|h| same_vault && h.device != own && log.device_key(h.device).is_some()) {
            let position = head.position;
            match log.hash_at(position.sequence) {
                Some(hash) if hash != position.hash => report.forked.push(head.device),
                None => report.ahead.push(head.device),
                Some(_) => {}
            }
            if let Some(shown) = back_end
                && shown.is_none_or(|b| position.sequence > b.sequence)
            {
                report.withheld_from.push(head.device);
            }
            let matches = log.hash_at(position.sequence) == Some(position.hash);
            for candidate in std::iter::once(head).chain(self.later.get(&head.device).into_iter().flat_map(BTreeMap::values)) {
                if candidate.time_ms > now_ms.saturating_add(FUTURE_SKEW_MS) {
                    continue;
                }
                let age = now_ms.saturating_sub(candidate.time_ms);
                newest = Some(newest.map_or(age, |n| n.min(age)));
                if matches && age < max_age_ms && confirmed.is_none_or(|(_, a)| age < a) {
                    confirmed = Some((head.device, age));
                }
            }
        }
        report.view = if !log.is_empty() && log.devices().all(|d| d == own) {
            ViewCheck::SingleDevice
        } else if let Some((device, age_ms)) = confirmed {
            ViewCheck::Confirmed { device, age_ms }
        } else {
            ViewCheck::Unconfirmed { newest_age_ms: newest }
        };
        report
    }
}
