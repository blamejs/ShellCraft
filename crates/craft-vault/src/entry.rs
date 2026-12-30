//! Log entries and drafts: the signed header, the body, and their byte forms.

use std::fmt;

use craft_keywrap::{PUBLIC_KEY_LEN as WRAP_KEY_LEN, PublicKey as WrapPublicKey};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

use crate::codec::{DecodeError, Reader};

/// The format version this crate writes and reads, for entries, drafts and signed heads.
pub const FORMAT_VERSION: u16 = 1;

/// The largest body an entry or draft holds, in bytes.
pub const MAX_BODY: usize = 64 * 1024;

/// The length of an entry header in bytes.
pub const HEADER_LEN: usize = 176;

/// The length of an Ed25519 signature in bytes.
pub const SIGNATURE_LEN: usize = 64;

/// The length of a draft's fixed fields in bytes, before its body.
pub const DRAFT_HEADER_LEN: usize = 72;

/// The length of a device-add entry's body: the new device's id, its Ed25519 public key and the
/// public key that item keys are wrapped to.
pub const DEVICE_ADD_BODY_LEN: usize = 16 + 32 + WRAP_KEY_LEN;

/// The length of a recovery-key entry's body: the recovery public key that item keys are wrapped
/// to.
pub const RECOVERY_KEY_BODY_LEN: usize = WRAP_KEY_LEN;

/// The length of a delete entry's body: the sequence below which the item's versions are deleted.
pub const DELETE_BODY_LEN: usize = 8;

/// The length of a [`Tombstone`]'s byte form: an entry's header and signature.
pub const TOMBSTONE_LEN: usize = HEADER_LEN + SIGNATURE_LEN;

const ENTRY_SIGNATURE_CONTEXT: &[u8] = b"craft-vault entry signature v1\0";
const ENTRY_HASH_CONTEXT: &str = "craft-vault entry hash v1";
const BODY_HASH_CONTEXT: &str = "craft-vault entry body v1";

macro_rules! id16 {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub [u8; 16]);
    };
}

id16!(
    /// A vault's id.
    VaultId
);
id16!(
    /// A device's id within a vault.
    DeviceId
);
id16!(
    /// An item's id. Device-add entries carry the zero id.
    ItemId
);

/// A BLAKE3 hash: of an entry, which chains the log, or of a body or a wrap set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EntryHash(pub [u8; 32]);

impl EntryHash {
    /// The previous hash of the first entry in a log.
    pub const ZERO: Self = Self([0; 32]);
}

/// What an entry does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EntryKind {
    /// Adds a device and its public key to the vault. The first entry of every log is one,
    /// adding the vault's first device.
    DeviceAdd,
    /// A new version of an item, whose body is sealed by the caller.
    Item,
    /// Sets the vault's recovery public key, which every item that leaves its device is also
    /// wrapped to. The log accepts it only as the vault's second entry.
    RecoveryKey,
    /// Deletes the versions of an item that are earlier in the log than a sequence it names. Their
    /// bodies may then be removed from the log, leaving [`Tombstone`]s, once a checkpoint that two
    /// devices signed holds the delete.
    Delete,
}

impl EntryKind {
    fn code(self) -> u16 {
        match self {
            Self::DeviceAdd => 1,
            Self::Item => 2,
            Self::RecoveryKey => 3,
            Self::Delete => 4,
        }
    }

    fn from_code(code: u16) -> Result<Self, DecodeError> {
        match code {
            1 => Ok(Self::DeviceAdd),
            2 => Ok(Self::Item),
            3 => Ok(Self::RecoveryKey),
            4 => Ok(Self::Delete),
            other => Err(DecodeError::UnknownKind(other)),
        }
    }
}

/// The signed fields of an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// What the entry does.
    pub kind: EntryKind,
    /// The vault the entry belongs to.
    pub vault: VaultId,
    /// The entry's place in the log, counted from 0.
    pub sequence: u64,
    /// The hash of the entry before it, or [`EntryHash::ZERO`] for the first entry.
    pub previous: EntryHash,
    /// The device that signed the entry.
    pub device: DeviceId,
    /// When the device wrote the entry, in milliseconds since the Unix epoch, by its own clock.
    pub time_ms: u64,
    /// The item the entry holds a version of or deletes versions of; zero for a device add or a
    /// recovery key.
    pub item: ItemId,
    /// The writer's Lamport counter for the item; zero for every kind but an item version.
    pub counter: u64,
    /// The hash of the item's key-wrap set; zero for every kind but an item version.
    pub wrap_set: EntryHash,
    /// The BLAKE3 hash of the body.
    pub body_hash: EntryHash,
    /// The body's length in bytes.
    pub body_len: u32,
}

impl Header {
    fn to_bytes(self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        let mut at = 0;
        let mut put = |bytes: &[u8]| {
            out[at..at + bytes.len()].copy_from_slice(bytes);
            at += bytes.len();
        };
        put(&FORMAT_VERSION.to_be_bytes());
        put(&self.kind.code().to_be_bytes());
        put(&self.vault.0);
        put(&self.sequence.to_be_bytes());
        put(&self.previous.0);
        put(&self.device.0);
        put(&self.time_ms.to_be_bytes());
        put(&self.item.0);
        put(&self.counter.to_be_bytes());
        put(&self.wrap_set.0);
        put(&self.body_hash.0);
        put(&self.body_len.to_be_bytes());
        out
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let version = r.u16()?;
        if version != FORMAT_VERSION {
            return Err(DecodeError::UnsupportedVersion(version));
        }
        Ok(Self {
            kind: EntryKind::from_code(r.u16()?)?,
            vault: VaultId(r.array()?),
            sequence: r.u64()?,
            previous: EntryHash(r.array()?),
            device: DeviceId(r.array()?),
            time_ms: r.u64()?,
            item: ItemId(r.array()?),
            counter: r.u64()?,
            wrap_set: EntryHash(r.array()?),
            body_hash: EntryHash(r.array()?),
            body_len: r.u32()?,
        })
    }
}

/// The BLAKE3 hash an entry header records for `body`.
pub fn body_hash(body: &[u8]) -> EntryHash {
    EntryHash(blake3::derive_key(BODY_HASH_CONTEXT, body))
}

/// Why a draft could not be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftError {
    /// The body is longer than [`MAX_BODY`].
    BodyTooLarge(usize),
}

impl fmt::Display for DraftError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BodyTooLarge(n) => write!(f, "the body is {n} bytes, more than {MAX_BODY} allowed"),
        }
    }
}

impl std::error::Error for DraftError {}

/// An entry before it has a place in the log: what the device wrote, without a sequence, a
/// previous hash or a signature. The outbox holds drafts, and signs them when it knows the head
/// they follow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryDraft {
    kind: EntryKind,
    time_ms: u64,
    item: ItemId,
    counter: u64,
    wrap_set: EntryHash,
    body: Vec<u8>,
}

impl EntryDraft {
    /// A new version of `item`, with the writer's Lamport `counter`, the hash of its key-wrap set
    /// and its sealed `body`, written at `time_ms`.
    pub fn item(item: ItemId, counter: u64, wrap_set: EntryHash, mut body: Vec<u8>, time_ms: u64) -> Result<Self, DraftError> {
        if body.len() > MAX_BODY {
            return Err(DraftError::BodyTooLarge(body.len()));
        }
        // An outbox counts the body's length, so the draft keeps no spare capacity.
        body.shrink_to_fit();
        Ok(Self { kind: EntryKind::Item, time_ms, item, counter, wrap_set, body })
    }

    /// Adds `device` with the signing key `key` and the key `wrap_key` that item keys are wrapped
    /// to, written at `time_ms`.
    pub fn device_add(device: DeviceId, key: &VerifyingKey, wrap_key: &WrapPublicKey, time_ms: u64) -> Self {
        let mut body = Vec::with_capacity(DEVICE_ADD_BODY_LEN);
        body.extend_from_slice(&device.0);
        body.extend_from_slice(key.as_bytes());
        body.extend_from_slice(wrap_key.as_bytes());
        Self { kind: EntryKind::DeviceAdd, time_ms, item: ItemId::default(), counter: 0, wrap_set: EntryHash::ZERO, body }
    }

    /// Sets the vault's recovery public key to `key`, written at `time_ms`.
    pub fn recovery_key(key: &WrapPublicKey, time_ms: u64) -> Self {
        let body = key.as_bytes().to_vec();
        Self { kind: EntryKind::RecoveryKey, time_ms, item: ItemId::default(), counter: 0, wrap_set: EntryHash::ZERO, body }
    }

    /// Deletes the versions of `item` whose entries are at sequences below `below`, written at
    /// `time_ms`. The log accepts it only at a sequence of `below` or later, and `below` must be
    /// at least 1. A version that waits in an outbox has no sequence yet, so the caller removes it
    /// with [`crate::Outbox::discard_item`] before it queues the delete.
    pub fn delete(item: ItemId, below: u64, time_ms: u64) -> Self {
        let body = below.to_be_bytes().to_vec();
        Self { kind: EntryKind::Delete, time_ms, item, counter: 0, wrap_set: EntryHash::ZERO, body }
    }

    /// What the entry does.
    pub fn kind(&self) -> EntryKind {
        self.kind
    }

    /// When the device wrote it, in milliseconds since the Unix epoch.
    pub fn time_ms(&self) -> u64 {
        self.time_ms
    }

    /// The item it holds a version of or deletes versions of; zero for a device add or a recovery
    /// key.
    pub fn item_id(&self) -> ItemId {
        self.item
    }

    /// The hash of the item's key-wrap set; zero for a device add, a recovery key, a delete and an
    /// item under the vault key.
    pub fn wrap_set(&self) -> EntryHash {
        self.wrap_set
    }

    /// The body.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// Whether `entry` represents this draft, independently of where it was put in the log.
    pub(crate) fn matches_entry(&self, entry: &Entry) -> bool {
        let header = entry.header();
        self.kind == header.kind
            && self.time_ms == header.time_ms
            && self.item == header.item
            && self.counter == header.counter
            && self.wrap_set == header.wrap_set
            && self.body == entry.body()
    }

    /// Replaces the hash of the item's key-wrap set, after its item key was wrapped again.
    pub(crate) fn set_wrap_set(&mut self, wrap_set: EntryHash) {
        self.wrap_set = wrap_set;
    }

    /// The device a device-add draft adds, its public key and the bytes of its wrap key, or `None`
    /// for another kind or a malformed body.
    pub(crate) fn added_keys(&self) -> Option<(DeviceId, [u8; 32], &[u8])> {
        read_device_add(self.kind, &self.body)
    }

    /// Whether a field that only an item uses is set, which a log refuses for other kinds.
    pub(crate) fn has_item_fields(&self) -> bool {
        self.item != ItemId::default() || self.has_version_fields()
    }

    /// Whether a field that only an item version uses is set, which a log refuses for a delete.
    pub(crate) fn has_version_fields(&self) -> bool {
        self.counter != 0 || self.wrap_set != EntryHash::ZERO
    }

    /// The sequence below which a delete draft deletes its item's versions, or `None` for another
    /// kind or a malformed body.
    pub(crate) fn deleted_below(&self) -> Option<u64> {
        read_delete(self.kind, &self.body)
    }

    /// The length of the entry this draft signs into, in bytes.
    pub fn entry_len(&self) -> usize {
        HEADER_LEN + SIGNATURE_LEN + self.body.len()
    }

    /// The draft's byte form: its fixed fields, then the body.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(DRAFT_HEADER_LEN + self.body.len());
        out.extend_from_slice(&FORMAT_VERSION.to_be_bytes());
        out.extend_from_slice(&self.kind.code().to_be_bytes());
        out.extend_from_slice(&self.time_ms.to_be_bytes());
        out.extend_from_slice(&self.item.0);
        out.extend_from_slice(&self.counter.to_be_bytes());
        out.extend_from_slice(&self.wrap_set.0);
        // MAX_BODY fits in a u32, and the constructors keep the body within it.
        out.extend_from_slice(&(self.body.len() as u32).to_be_bytes());
        out.extend_from_slice(&self.body);
        out
    }

    /// Reads a draft written by [`Self::to_bytes`]. The bytes must hold exactly one draft.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(bytes);
        let version = r.u16()?;
        if version != FORMAT_VERSION {
            return Err(DecodeError::UnsupportedVersion(version));
        }
        let kind = EntryKind::from_code(r.u16()?)?;
        let time_ms = r.u64()?;
        let item = ItemId(r.array()?);
        let counter = r.u64()?;
        let wrap_set = EntryHash(r.array()?);
        let len = r.u32()?;
        let body = read_body(&mut r, len)?;
        r.finish()?;
        Ok(Self { kind, time_ms, item, counter, wrap_set, body })
    }
}

/// Splits a device-add body into the device's id, its public key and the bytes of its wrap key.
fn read_device_add(kind: EntryKind, body: &[u8]) -> Option<(DeviceId, [u8; 32], &[u8])> {
    if kind != EntryKind::DeviceAdd || body.len() != DEVICE_ADD_BODY_LEN {
        return None;
    }
    let (id, rest) = body.split_at_checked(16)?;
    let (key, wrap_key) = rest.split_at_checked(32)?;
    Some((DeviceId(id.try_into().ok()?), key.try_into().ok()?, wrap_key))
}

/// Reads the sequence a delete's body names.
fn read_delete(kind: EntryKind, body: &[u8]) -> Option<u64> {
    if kind != EntryKind::Delete {
        return None;
    }
    Some(u64::from_be_bytes(body.try_into().ok()?))
}

fn read_body(r: &mut Reader<'_>, len: u32) -> Result<Vec<u8>, DecodeError> {
    match usize::try_from(len) {
        Ok(n) if n <= MAX_BODY => Ok(r.take(n)?.to_vec()),
        _ => Err(DecodeError::BodyTooLarge(len)),
    }
}

/// A signed log entry. Its body always hashes to the body hash in its header: [`Entry::sign`]
/// writes it so, and [`Entry::from_bytes`] refuses an entry that does not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    header: Header,
    signature: [u8; SIGNATURE_LEN],
    body: Vec<u8>,
    hash: EntryHash,
}

impl Entry {
    /// Signs `draft` with `key` as the entry at `sequence` after `previous`, written by `device`
    /// in `vault`.
    pub fn sign(vault: VaultId, sequence: u64, previous: EntryHash, device: DeviceId, key: &SigningKey, draft: &EntryDraft) -> Self {
        let header = Header {
            kind: draft.kind,
            vault,
            sequence,
            previous,
            device,
            time_ms: draft.time_ms,
            item: draft.item,
            counter: draft.counter,
            wrap_set: draft.wrap_set,
            body_hash: body_hash(&draft.body),
            // The draft constructors keep the body within MAX_BODY, which fits in a u32.
            body_len: draft.body.len() as u32,
        };
        let header_bytes = header.to_bytes();
        let signature = key.sign(&signed_message(&header_bytes)).to_bytes();
        let hash = entry_hash(&header_bytes, &signature);
        Self { header, signature, body: draft.body.clone(), hash }
    }

    /// The signed fields.
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// The body.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// The entry's hash, which the next entry names as its previous hash. It covers the header
    /// and the signature, and through the header's body hash, the body.
    pub fn hash(&self) -> EntryHash {
        self.hash
    }

    /// The entry's length in its byte form.
    pub fn len(&self) -> usize {
        HEADER_LEN + SIGNATURE_LEN + self.body.len()
    }

    /// Always false: an entry has at least its header.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Whether `key` made the entry's signature, under the strict rules of
    /// `VerifyingKey::verify_strict`.
    pub fn signed_by(&self, key: &VerifyingKey) -> bool {
        let message = signed_message(&self.header.to_bytes());
        key.verify_strict(&message, &Signature::from_bytes(&self.signature)).is_ok()
    }

    /// The device and public key a device-add entry adds, or `None` for another kind or a
    /// malformed body.
    pub fn added_device(&self) -> Option<(DeviceId, [u8; 32])> {
        read_device_add(self.header.kind, &self.body).map(|(device, key, _)| (device, key))
    }

    /// The bytes of the wrap key a device-add entry adds, or `None` for another kind or a
    /// malformed body. The log checks that they are a valid key.
    pub fn added_wrap_key(&self) -> Option<&[u8]> {
        read_device_add(self.header.kind, &self.body).map(|(_, _, wrap_key)| wrap_key)
    }

    /// The sequence below which a delete entry deletes its item's versions, or `None` for another
    /// kind or a malformed body. The log checks the value against the entry's sequence.
    pub fn deleted_below(&self) -> Option<u64> {
        read_delete(self.header.kind, &self.body)
    }

    /// The entry without its body: what the log keeps of an item version once a delete has
    /// removed it.
    pub fn tombstone(&self) -> Tombstone {
        Tombstone { header: self.header, signature: self.signature, hash: self.hash }
    }

    /// The draft the entry was signed from.
    pub fn to_draft(&self) -> EntryDraft {
        EntryDraft {
            kind: self.header.kind,
            time_ms: self.header.time_ms,
            item: self.header.item,
            counter: self.header.counter,
            wrap_set: self.header.wrap_set,
            body: self.body.clone(),
        }
    }

    /// The entry's byte form: the header, the signature, then the body.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.len());
        out.extend_from_slice(&self.header.to_bytes());
        out.extend_from_slice(&self.signature);
        out.extend_from_slice(&self.body);
        out
    }

    /// Reads an entry written by [`Self::to_bytes`]. The bytes must hold exactly one entry, and
    /// the body must match the header's body hash. The signature is not checked here; the log
    /// checks it against the key of the device that signed it.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(bytes);
        let header_bytes = r.take(HEADER_LEN)?;
        let header = Header::read(&mut Reader::new(header_bytes))?;
        let signature: [u8; SIGNATURE_LEN] = r.array()?;
        let body = read_body(&mut r, header.body_len)?;
        r.finish()?;
        if body_hash(&body) != header.body_hash {
            return Err(DecodeError::BodyHashMismatch);
        }
        let hash = entry_hash(header_bytes, &signature);
        Ok(Self { header, signature, body, hash })
    }
}

/// An entry whose body was removed: its header and signature, which still give its hash, so the
/// log's chain verifies through it. Only an item version's entry can become one, and only after a
/// delete entry removed the version (see [`crate::Log::accept_tombstone`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tombstone {
    header: Header,
    signature: [u8; SIGNATURE_LEN],
    hash: EntryHash,
}

impl Tombstone {
    /// The signed fields of the removed entry.
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// The removed entry's hash.
    pub fn hash(&self) -> EntryHash {
        self.hash
    }

    /// Whether `key` made the removed entry's signature, under the strict rules of
    /// `VerifyingKey::verify_strict`.
    pub fn signed_by(&self, key: &VerifyingKey) -> bool {
        let message = signed_message(&self.header.to_bytes());
        key.verify_strict(&message, &Signature::from_bytes(&self.signature)).is_ok()
    }

    /// The tombstone's byte form, [`TOMBSTONE_LEN`] bytes: the header, then the signature.
    pub fn to_bytes(&self) -> [u8; TOMBSTONE_LEN] {
        let mut out = [0u8; TOMBSTONE_LEN];
        out[..HEADER_LEN].copy_from_slice(&self.header.to_bytes());
        out[HEADER_LEN..].copy_from_slice(&self.signature);
        out
    }

    /// Reads a tombstone written by [`Self::to_bytes`]. It refuses a header whose body length is
    /// over [`MAX_BODY`]. The signature is not checked here; the log checks it.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(bytes);
        let header_bytes = r.take(HEADER_LEN)?;
        let header = Header::read(&mut Reader::new(header_bytes))?;
        let signature: [u8; SIGNATURE_LEN] = r.array()?;
        r.finish()?;
        if usize::try_from(header.body_len).ok().is_none_or(|n| n > MAX_BODY) {
            return Err(DecodeError::BodyTooLarge(header.body_len));
        }
        let hash = entry_hash(header_bytes, &signature);
        Ok(Self { header, signature, hash })
    }
}

fn signed_message(header: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(ENTRY_SIGNATURE_CONTEXT.len() + header.len());
    message.extend_from_slice(ENTRY_SIGNATURE_CONTEXT);
    message.extend_from_slice(header);
    message
}

fn entry_hash(header: &[u8], signature: &[u8]) -> EntryHash {
    let mut hasher = blake3::Hasher::new_derive_key(ENTRY_HASH_CONTEXT);
    hasher.update(header);
    hasher.update(signature);
    EntryHash(*hasher.finalize().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }

    fn draft(body: &[u8]) -> EntryDraft {
        EntryDraft::item(ItemId([7; 16]), 3, EntryHash([9; 32]), body.to_vec(), 1_000).unwrap()
    }

    #[test]
    fn an_entry_reads_back_with_the_same_hash_and_signature() {
        let entry = Entry::sign(VaultId([1; 16]), 4, EntryHash([2; 32]), DeviceId([3; 16]), &key(1), &draft(b"sealed"));
        let read = Entry::from_bytes(&entry.to_bytes()).unwrap();
        assert_eq!(read, entry);
        assert!(read.signed_by(&key(1).verifying_key()));
        assert!(!read.signed_by(&key(2).verifying_key()));
    }

    #[test]
    fn a_changed_header_field_changes_the_hash_and_breaks_the_signature() {
        let entry = Entry::sign(VaultId([1; 16]), 4, EntryHash([2; 32]), DeviceId([3; 16]), &key(1), &draft(b"sealed"));
        let mut bytes = entry.to_bytes();
        // The last byte of the sequence number.
        bytes[2 + 2 + 16 + 7] ^= 1;
        let changed = Entry::from_bytes(&bytes).unwrap();
        assert_ne!(changed.hash(), entry.hash());
        assert!(!changed.signed_by(&key(1).verifying_key()));
    }

    #[test]
    fn a_changed_body_is_refused() {
        let entry = Entry::sign(VaultId([1; 16]), 0, EntryHash::ZERO, DeviceId([3; 16]), &key(1), &draft(b"sealed"));
        let mut bytes = entry.to_bytes();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        assert_eq!(Entry::from_bytes(&bytes), Err(DecodeError::BodyHashMismatch));
    }

    #[test]
    fn a_body_over_the_limit_is_refused_before_it_is_read() {
        assert_eq!(draft_err(MAX_BODY + 1), DraftError::BodyTooLarge(MAX_BODY + 1));
        let entry = Entry::sign(VaultId([1; 16]), 0, EntryHash::ZERO, DeviceId([3; 16]), &key(1), &draft(b""));
        let mut bytes = entry.to_bytes();
        let over = (MAX_BODY as u32 + 1).to_be_bytes();
        bytes[HEADER_LEN - 4..HEADER_LEN].copy_from_slice(&over);
        assert_eq!(Entry::from_bytes(&bytes), Err(DecodeError::BodyTooLarge(MAX_BODY as u32 + 1)));
    }

    fn draft_err(len: usize) -> DraftError {
        match EntryDraft::item(ItemId::default(), 0, EntryHash::ZERO, vec![0; len], 0) {
            Ok(_) => panic!("a body of {len} bytes was accepted"),
            Err(e) => e,
        }
    }

    #[test]
    fn a_draft_reads_back_and_signs_to_the_same_entry() {
        let d = draft(b"sealed");
        assert_eq!(EntryDraft::from_bytes(&d.to_bytes()).unwrap(), d);
        let entry = Entry::sign(VaultId([1; 16]), 0, EntryHash::ZERO, DeviceId([3; 16]), &key(1), &d);
        assert_eq!(entry.to_draft(), d);
    }

    #[test]
    fn a_device_add_names_its_device_and_key() {
        let new = key(5).verifying_key();
        let wrap_key = craft_keywrap::SecretKey::from_seed(&[5; 32]).public_key().clone();
        let d = EntryDraft::device_add(DeviceId([5; 16]), &new, &wrap_key, 0);
        let entry = Entry::sign(VaultId([1; 16]), 0, EntryHash::ZERO, DeviceId([3; 16]), &key(1), &d);
        assert_eq!(entry.added_device(), Some((DeviceId([5; 16]), *new.as_bytes())));
        assert_eq!(entry.added_wrap_key(), Some(&wrap_key.as_bytes()[..]));
    }
}
