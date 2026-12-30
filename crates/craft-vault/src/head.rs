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

/// The most differing heads a [`HeadBook`] holds for each device as proof of its forks, one for each
/// sequence: 8. A device with a differing head at one more sequence is listed as forked for every
/// log.
pub const MAX_FORK_PROOFS: usize = 8;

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

/// What [`HeadBook::record`] did with a head. It says which head the book keeps. A fork that the
/// head proves is listed by [`HeadBook::report`] after every one of these results.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recorded {
    /// The head is now the device's kept head, in place of the one kept before.
    Kept,
    /// The kept head stays: it is as new or newer, or this one names the same entry with a later
    /// time that is more than [`FUTURE_SKEW_MS`] ahead. The book stores a head of the second kind
    /// until this device's clock catches up with it.
    Older,
    /// Of this head and the device's kept head, the one that names the earlier entry names one
    /// the log holds with a different hash: the device held an entry that is not in this log. The
    /// head that names the later entry is the kept one, and [`HeadBook::report`] lists the device
    /// in [`HeadReport::forked`] for this log from then on.
    Forked,
}

/// Why [`HeadBook::record`] refused a head. A refused head never becomes the kept one. After
/// [`HeadError::WentBack`] and [`HeadError::Conflict`] the book still remembers a fork that the
/// head proves; every other refusal leaves the book as it was.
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
    /// the device's own log went back. When the log holds or expects a different hash at the
    /// sequence of either head, [`HeadBook::report`] lists the device in [`HeadReport::forked`]
    /// too.
    WentBack(DeviceId),
    /// The head names another entry at the same sequence as the device's kept head: the device
    /// signed two different logs, and [`HeadBook::report`] lists it in [`HeadReport::forked`] for
    /// every log from then on.
    Conflict(DeviceId),
    /// The head verifies against the log's key for the device, but that key is not the one that
    /// verified the device's kept head: the two logs added the device with different keys, so
    /// they are forks of each other.
    KeyChanged(DeviceId),
}

impl fmt::Display for HeadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongVault => f.write_str("the head belongs to another vault"),
            Self::UnknownDevice(_) => f.write_str("the head is signed by a device that is not in the vault"),
            Self::BadSignature => f.write_str("the head's signature does not verify"),
            Self::WentBack(_) => f.write_str("a device's newer head names an earlier entry than its older head"),
            Self::Conflict(_) => f.write_str("a device signed heads that name two different entries at one sequence"),
            Self::KeyChanged(_) => f.write_str("the log holds another key for the device than the one that verified its kept head"),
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
    /// confirmed by that head. [`HeadBook::get`] returns the head, whose position is the last
    /// entry it confirms.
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
        /// clock skew. Only heads of devices that the log holds with the key that verified the
        /// head are counted.
        newest_age_ms: Option<u64>,
    },
    /// The vault holds only this device, so no other device's head can confirm the view; only
    /// the back ends' heads are compared. An empty log, which has no device yet, is
    /// [`ViewCheck::Unconfirmed`], and so is a log that holds only this device while the book
    /// keeps a head of another one: that log is an old copy or a fork.
    SingleDevice,
}

/// What [`HeadBook::report`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadReport {
    /// Other devices whose head, or another head held as proof of a fork, names an entry this log
    /// holds or expects with a different hash, that signed heads for two different entries at one
    /// sequence or needed more proofs than [`MAX_FORK_PROOFS`], or whose head was verified with
    /// another key than the one this log holds for the device.
    pub forked: Vec<DeviceId>,
    /// Other devices, not listed as forked, whose head is past this log's head; their entries can
    /// be fetched.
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

/// The newest verified head from each device of one vault, each with the key that verified it.
/// A kept head confirms a view in [`HeadBook::report`] only against a log that holds that same
/// key for its device.
#[derive(Clone, Debug)]
pub struct HeadBook {
    vault: VaultId,
    heads: BTreeMap<DeviceId, Kept>,
}

/// What the book holds for one device.
#[derive(Clone, Debug)]
struct Kept {
    head: SignedHead,
    /// The key that verified `head`, `fork` and `later`.
    key: VerifyingKey,
    /// What the device's heads have shown about forks.
    fork: Fork,
    /// The device's other heads of the same entry as `head` that were stamped more than
    /// [`FUTURE_SKEW_MS`] ahead when they arrived or were replaced, by time, each later than
    /// `head`, at most [`MAX_DEFERRED_HEADS`].
    later: BTreeMap<u64, SignedHead>,
}

impl Kept {
    /// Stores `head`, stamped ahead of the allowed skew, and past [`MAX_DEFERRED_HEADS`] drops
    /// the one with the earliest time.
    fn defer(&mut self, head: SignedHead) {
        self.later.entry(head.time_ms).or_insert(head);
        if self.later.len() > MAX_DEFERRED_HEADS {
            self.later.pop_first();
        }
    }

    /// Replaces the kept head with the latest stored head whose time is at most `limit`, when
    /// that is later than the kept head's time.
    fn catch_up(&mut self, limit: u64) {
        if let Some(due) = self.later.range(..=limit).next_back().map(|(_, later)| *later)
            && due.time_ms > self.head.time_ms
        {
            self.keep(due);
        }
    }

    /// Makes `head` the kept head. Stored heads stay only when they name the same entry with a
    /// later time.
    fn keep(&mut self, head: SignedHead) {
        self.later.retain(|&time_ms, later| later.position == head.position && time_ms > head.time_ms);
        self.head = head;
    }
}

/// The logs a device has forked from, as far as its heads have shown it. A log that
/// [`Fork::compare`] found a fork from stays one, whatever is compared after it.
#[derive(Clone, Debug)]
enum Fork {
    /// Heads that named an entry a log held with a different hash, one for each sequence and at
    /// most [`MAX_FORK_PROOFS`]. The device has forked from every log that holds another entry at
    /// the sequence of one of them.
    Proofs(Vec<SignedHead>),
    /// The device has forked from every log: it signed heads for two different entries at one
    /// sequence, or it needed more proofs than the book holds.
    EveryLog,
}

impl Fork {
    /// Compares `head` with the proofs held and with `log`. A proof that names another entry at the
    /// same sequence makes the device forked from every log, and one that names the same entry
    /// already covers `head`. Otherwise `head` is held as proof when it differs from `log`, also
    /// when a proof held differs from `log` too: another log can hold the entry of that proof and
    /// not the entry of `head`. A log only appends, so a proof that differs from it always does.
    fn compare(&mut self, log: &Log, head: &SignedHead) {
        let Self::Proofs(proofs) = self else { return };
        match proofs.iter().find(|proof| proof.position.sequence == head.position.sequence) {
            Some(proof) if proof.position.hash == head.position.hash => {}
            Some(_) => *self = Self::EveryLog,
            None if !differs(log, head) => {}
            None if proofs.len() < MAX_FORK_PROOFS => proofs.push(*head),
            None => *self = Self::EveryLog,
        }
    }

    /// Whether the device is known to have forked from `log`.
    fn differs_from(&self, log: &Log) -> bool {
        match self {
            Self::Proofs(proofs) => proofs.iter().any(|head| differs(log, head)),
            Self::EveryLog => true,
        }
    }
}

/// Whether `log` holds, or expects, a different entry at the sequence `head` names.
fn differs(log: &Log, head: &SignedHead) -> bool {
    log.known_hash_at(head.position.sequence).is_some_and(|hash| hash != head.position.hash)
}

impl HeadBook {
    /// An empty book for `vault`.
    pub fn new(vault: VaultId) -> Self {
        Self { vault, heads: BTreeMap::new() }
    }

    /// The vault.
    pub fn vault(&self) -> VaultId {
        self.vault
    }

    /// The kept head of `device`.
    pub fn get(&self, device: DeviceId) -> Option<&SignedHead> {
        self.heads.get(&device).map(|kept| &kept.head)
    }

    /// Checks `head` against the device's key in `log` and keeps it when it is the device's
    /// newest, at `now_ms` by this device's clock.
    ///
    /// Of two heads of one device that name different sequences, the one that names the earlier
    /// entry must not have the later time, in whichever order they arrive: when it does, the
    /// head is refused as [`HeadError::WentBack`]. The check is skipped when that later time is
    /// more than [`FUTURE_SKEW_MS`] ahead of `now_ms`, since a clock that ran ahead says nothing
    /// about the order. A head that names a later entry than the kept one replaces it. Of the
    /// heads that name the same entry, the kept one is the latest whose time is at most
    /// [`FUTURE_SKEW_MS`] ahead of `now_ms`, or the earliest while every one is stamped later
    /// than that, so a device that corrects a clock that ran ahead can confirm views again. The
    /// book stores the other heads stamped that far ahead beside the kept one, up to
    /// [`MAX_DEFERRED_HEADS`] per device, in whichever order they arrive, a kept head that an
    /// earlier one replaces included. Each one counts once it is at most [`FUTURE_SKEW_MS`] ahead
    /// of this device's clock, and the latest one that counts replaces an older kept head at the
    /// next call.
    ///
    /// A head that names another entry than the kept head at one sequence is refused as
    /// [`HeadError::Conflict`]. No log can hold both entries, so the device is listed in
    /// [`HeadReport::forked`] for every log after that. The device is listed for every log too when
    /// the head names another entry at the sequence of a head held as proof of a fork, whatever the
    /// result of this call is.
    ///
    /// The kept head and `head` are both compared with `log`, whether `head` is then kept, set
    /// aside or refused as [`HeadError::WentBack`]. When `log` holds or expects a different hash at
    /// the sequence of either one, the device is listed in [`HeadReport::forked`] for `log` from
    /// then on, in whichever order the two arrive and whatever is recorded later. When the one that
    /// differs names the earlier entry and the head is not refused, the book keeps the head that
    /// names the later entry and the result is [`Recorded::Forked`].
    ///
    /// The book holds each head that differs from `log` as proof, one for each sequence, and
    /// [`Self::report`] compares every one of them with the log it is given. A head that differed
    /// from the log it was recorded with is therefore a fork in any other log that holds or expects
    /// a different hash at its sequence. The book holds up to [`MAX_FORK_PROOFS`] for each device
    /// and never replaces one. A device with a differing head at one more sequence is listed as
    /// forked for every log.
    ///
    /// The comparison uses the hashes `log` holds or expects at that time. A head that matches
    /// `log`, or names a sequence the log knows no hash for, is compared with other logs and later
    /// entries only while it is the kept head. What the book knows about forks lasts as long as the book.
    /// [`Self::get`] returns the kept head, and a new book starts without the proofs.
    ///
    /// The book keeps the key that verified each head. When the head verifies against `log`'s key
    /// for the device but that key is not the one kept with the device's head, the head is
    /// refused as [`HeadError::KeyChanged`] and the kept head stays. A head that does not verify
    /// against `log`'s key is refused as [`HeadError::BadSignature`] first.
    pub fn record(&mut self, log: &Log, head: SignedHead, now_ms: u64) -> Result<Recorded, HeadError> {
        if head.vault != self.vault || log.vault() != self.vault {
            return Err(HeadError::WrongVault);
        }
        let key = log.device_key(head.device).ok_or(HeadError::UnknownDevice(head.device))?;
        if !head.signed_by(key) {
            return Err(HeadError::BadSignature);
        }
        let Some(held) = self.heads.get_mut(&head.device) else {
            let mut fork = Fork::Proofs(Vec::new());
            fork.compare(log, &head);
            self.heads.insert(head.device, Kept { head, key: *key, fork, later: BTreeMap::new() });
            return Ok(Recorded::Kept);
        };
        if held.key != *key {
            return Err(HeadError::KeyChanged(head.device));
        }
        let limit = now_ms.saturating_add(FUTURE_SKEW_MS);
        let from_future = |h: &SignedHead| h.time_ms > limit;
        held.catch_up(limit);
        let kept = held.head;
        // Before any refusal: a refused head is signed too, and proves a fork as well as a kept one.
        // The stored heads name the kept head's entry, so comparing the kept head covers them.
        held.fork.compare(log, &kept);
        held.fork.compare(log, &head);
        let order = head.position.sequence.cmp(&kept.position.sequence);
        let (lower, higher) = match order {
            Ordering::Less => (head, kept),
            Ordering::Equal | Ordering::Greater => (kept, head),
        };
        match order {
            Ordering::Equal if head.position.hash != kept.position.hash => {
                held.fork = Fork::EveryLog;
                return Err(HeadError::Conflict(head.device));
            }
            Ordering::Equal if head.time_ms == kept.time_ms => return Ok(Recorded::Older),
            Ordering::Equal if head.time_ms < kept.time_ms && !from_future(&kept) => return Ok(Recorded::Older),
            Ordering::Equal if head.time_ms > kept.time_ms && from_future(&head) => {
                held.defer(head);
                return Ok(Recorded::Older);
            }
            Ordering::Equal => {
                held.keep(head);
                if from_future(&kept) {
                    held.defer(kept);
                }
                return Ok(Recorded::Kept);
            }
            Ordering::Less | Ordering::Greater if lower.time_ms > higher.time_ms && !from_future(&lower) => {
                return Err(HeadError::WentBack(head.device));
            }
            Ordering::Less | Ordering::Greater if differs(log, &lower) => {
                held.keep(higher);
                return Ok(Recorded::Forked);
            }
            Ordering::Less => return Ok(Recorded::Older),
            Ordering::Greater => {}
        }
        held.keep(head);
        Ok(Recorded::Kept)
    }

    /// Compares the kept heads of devices other than `own` with `log` and with `back_end`, the
    /// head a back end shows (`None` when none was asked, `Some(None)` for an empty log there),
    /// at `now_ms` by this device's clock. A head confirms the view when it is less than
    /// `max_age_ms` old, at most [`FUTURE_SKEW_MS`] ahead of `now_ms`, and names an entry `log`
    /// holds with the same hash. A `log` of another vault than the book's is compared with no
    /// kept head. A kept head whose device `log` holds with another key than the one that verified
    /// the head comes from a log that added the device differently: its device is listed in
    /// [`HeadReport::forked`] and the head confirms nothing. A device that [`Self::record`] found
    /// to have forked from `log`, or from every log, is listed there too, and its kept head
    /// confirms nothing. When `log` started from a checkpoint, a head before it confirms nothing
    /// and does not count as ahead.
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
        for Kept { head, key, fork, later } in self.heads.values().filter(|k| same_vault && k.head.device != own) {
            match log.device_key(head.device) {
                None => continue,
                Some(log_key) if log_key != key => {
                    report.forked.push(head.device);
                    continue;
                }
                Some(_) => {}
            }
            let position = head.position;
            let forked = differs(log, head) || fork.differs_from(log);
            if forked {
                report.forked.push(head.device);
            } else if position.sequence >= log.start() && log.hash_at(position.sequence).is_none() {
                // Before the checkpoint a log started from, most entries have no hash to compare.
                report.ahead.push(head.device);
            }
            if let Some(shown) = back_end
                && shown.is_none_or(|b| position.sequence > b.sequence)
            {
                report.withheld_from.push(head.device);
            }
            // A head before the checkpoint a log started from has not reached the entries this
            // device holds, even when it names a key entry the log keeps.
            let matches = !forked && position.sequence >= log.start() && log.hash_at(position.sequence) == Some(position.hash);
            for candidate in std::iter::once(head).chain(later.values()) {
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
        let other_seen = same_vault && self.heads.keys().any(|d| *d != own);
        report.view = if !log.is_empty() && !other_seen && log.devices().all(|d| d == own) {
            ViewCheck::SingleDevice
        } else if let Some((device, age_ms)) = confirmed {
            ViewCheck::Confirmed { device, age_ms }
        } else {
            ViewCheck::Unconfirmed { newest_age_ms: newest }
        };
        report
    }
}
