//! Per-item keys and sync scopes: an item's body sealed under its own key, that key protected
//! under the vault key or wrapped to each device of the item's scope and to the recovery key, and
//! the signed wrap records that a key-wrap store keeps apart from the log.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use chacha20poly1305::{AeadInOut, KeyInit, Tag, XChaCha20Poly1305, XNonce};
use craft_keywrap::{Context, CryptoRng, Expected, PublicKey as WrapPublicKey, SecretKey as WrapSecretKey, UnwrapError, WRAP_LEN, Wrap, WrapError};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use zeroize::Zeroizing;

use crate::codec::{DecodeError, Reader};
use crate::entry::{DeviceId, Entry, EntryHash, EntryKind, ItemId, MAX_BODY, SIGNATURE_LEN, VaultId};
use crate::log::{Log, MAX_DEVICES};
use crate::merge::Basis;

/// The format version of sealed item bodies and wrap records.
pub const ITEM_FORMAT_VERSION: u16 = 1;

/// The length of a vault key and of an item key, in bytes.
pub const KEY_LEN: usize = 32;

/// The length of an XChaCha20-Poly1305 nonce.
pub const NONCE_LEN: usize = 24;

/// The length of an XChaCha20-Poly1305 tag.
pub const TAG_LEN: usize = 16;

/// The length of a [`WrapRecord`]'s byte form.
pub const WRAP_RECORD_LEN: usize = 2 + 16 + 16 + 4 + 1 + 16 + 16 + WRAP_LEN + SIGNATURE_LEN;

const CONTENT_CONTEXT: &[u8] = b"craft-vault item content v1\0";
const ITEM_KEY_CONTEXT: &[u8] = b"craft-vault item key under the vault key v1\0";
const VAULT_KEK_CONTEXT: &str = "craft-vault vault key: item key wrapping v1";
const WRAP_SUBJECT_CONTEXT: &str = "craft-vault item key wrap subject v1";
const WRAP_RECORD_SIGNATURE_CONTEXT: &[u8] = b"craft-vault wrap record signature v1\0";
const WRAP_SET_CONTEXT: &str = "craft-vault wrap set v1";

/// The vault key, which every enrolled device holds. It protects the item keys of items whose
/// scope is all enrolled devices and that are not wrapped per device. It is zeroed when dropped,
/// and its `Debug` form shows none of it.
pub struct VaultKey(Zeroizing<[u8; KEY_LEN]>);

impl VaultKey {
    /// The vault key with these bytes.
    pub fn from_bytes(bytes: &[u8; KEY_LEN]) -> Self {
        Self(Zeroizing::new(*bytes))
    }

    /// A new random vault key.
    pub fn generate(rng: &mut impl CryptoRng) -> Self {
        let mut key = Zeroizing::new([0u8; KEY_LEN]);
        rng.fill_bytes(&mut key[..]);
        Self(key)
    }

    /// The vault key's bytes, for the caller to keep in the device's key store or to wrap to
    /// another device with `craft-keywrap`; [`VaultKey::from_bytes`] restores the key. The copy is
    /// zeroed when dropped.
    pub fn to_bytes(&self) -> Zeroizing<[u8; KEY_LEN]> {
        self.0.clone()
    }

    /// The key that item keys are sealed under, derived from the vault key so that the vault key
    /// itself seals nothing.
    fn item_key_wrapping_key(&self) -> Zeroizing<[u8; KEY_LEN]> {
        Zeroizing::new(blake3::derive_key(VAULT_KEK_CONTEXT, &self.0[..]))
    }
}

impl fmt::Debug for VaultKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VaultKey(..)")
    }
}

/// An item's key for one key generation. It is zeroed when dropped, and its `Debug` form shows
/// none of it.
pub struct ItemKey(Zeroizing<[u8; KEY_LEN]>);

impl ItemKey {
    /// The item key with these bytes.
    pub fn from_bytes(bytes: &[u8; KEY_LEN]) -> Self {
        Self(Zeroizing::new(*bytes))
    }

    /// A new random item key, for a new item or a new key generation.
    pub fn generate(rng: &mut impl CryptoRng) -> Self {
        let mut key = Zeroizing::new([0u8; KEY_LEN]);
        rng.fill_bytes(&mut key[..]);
        Self(key)
    }

    /// The item key's bytes, for the caller to keep in the device's key store while a draft sealed
    /// under it waits in the outbox, so that the draft can be wrapped again after a restart;
    /// [`ItemKey::from_bytes`] restores the key. The copy is zeroed when dropped.
    pub fn to_bytes(&self) -> Zeroizing<[u8; KEY_LEN]> {
        self.0.clone()
    }
}

impl fmt::Debug for ItemKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ItemKey(..)")
    }
}

/// The longest grace period a secret item can have: 15 minutes, in milliseconds.
pub const MAX_GRACE_MS: u32 = 15 * 60 * 1000;

/// An item's class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    /// Readable on any device whose scope covers it once the vault is unlocked.
    Settings,
    /// Opened only as its [`Access`] rule allows: [`open_item`] refuses a secret whose rule needs
    /// the user's presence, and [`open_secret`] opens it with a [`Grant`] from a
    /// [`crate::PresenceGate`].
    Secret(Access),
}

impl Class {
    /// Whether a version of class `next` can be used with less of the user's presence than a
    /// version of this class: a secret that becomes settings, a secret that becomes
    /// [`Access::Unattended`], an [`Access::Presence`] secret that gets a grace period, or a longer
    /// grace period. The caller asks for the user's presence before it writes such a version.
    pub fn loosened_by(self, next: Class) -> bool {
        let rank = |class: Class| match class {
            Class::Settings => (0, 0),
            Class::Secret(Access::Unattended) => (1, 0),
            Class::Secret(Access::Grace(ms)) => (2, u32::MAX - ms),
            Class::Secret(Access::Presence) => (3, 0),
        };
        rank(next) < rank(self)
    }

    fn write(self, out: &mut Vec<u8>) {
        match self {
            Self::Settings => out.push(1),
            Self::Secret(access) => {
                let (code, ms) = match access {
                    Access::Presence => (1, 0),
                    Access::Grace(ms) => (2, ms),
                    Access::Unattended => (3, 0),
                };
                out.extend_from_slice(&[2, code]);
                out.extend_from_slice(&ms.to_be_bytes());
            }
        }
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        match r.u8()? {
            1 => Ok(Self::Settings),
            2 => {
                let code = r.u8()?;
                let ms = r.u32()?;
                // One canonical form: a grace period within its bounds, and no period otherwise.
                match (code, ms) {
                    (1, 0) => Ok(Self::Secret(Access::Presence)),
                    (2, 1..=MAX_GRACE_MS) => Ok(Self::Secret(Access::Grace(ms))),
                    (3, 0) => Ok(Self::Secret(Access::Unattended)),
                    _ => Err(DecodeError::Malformed("secret access")),
                }
            }
            _ => Err(DecodeError::Malformed("item class")),
        }
    }

    fn check(self) -> Result<(), ItemError> {
        match self {
            Self::Secret(Access::Grace(ms)) if ms == 0 || ms > MAX_GRACE_MS => Err(ItemError::BadGrace(ms)),
            _ => Ok(()),
        }
    }

    /// Whether opening an item of this class needs a [`Grant`].
    fn needs_grant(self) -> bool {
        matches!(self, Self::Secret(access) if access.needs_presence())
    }
}

/// When a secret item can be opened. The rule is in the sealed body's unencrypted header, which
/// the content's authentication tag and the entry's signature cover.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Access {
    /// Every use needs the user's presence. New secret items take this rule.
    #[default]
    Presence,
    /// A use needs the user's presence, or a confirmation of it for the same item less than this
    /// many milliseconds earlier: from 1 to [`MAX_GRACE_MS`].
    Grace(u32),
    /// Opened without the user's presence, for items that are used on every call, such as login
    /// sessions and the keys of a project's memory and conversations.
    Unattended,
}

impl Access {
    /// Whether opening an item with this rule needs the user's presence or a grace period.
    pub fn needs_presence(self) -> bool {
        !matches!(self, Self::Unattended)
    }
}

/// Leave to open one version of a secret item once, from [`crate::PresenceGate`]: after the
/// user's presence was confirmed, within the item's grace period, or for an item that needs no
/// presence. It is bound to the entry it was given for, whose hash covers the vault, the item and
/// the version, cannot be copied, and [`open_secret`] takes it.
#[derive(Debug, PartialEq, Eq)]
pub struct Grant {
    pub(crate) entry: EntryHash,
}

impl Grant {
    /// The entry this grant opens.
    pub fn entry(&self) -> EntryHash {
        self.entry
    }
}

/// How an item's key is protected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Protection {
    /// Sealed under the vault key, inside the item's body. Only for the scope
    /// [`Scope::AllDevices`].
    VaultKey,
    /// Wrapped to each device of the scope, and to the recovery key when the item leaves its
    /// device, in wrap records outside the log.
    Wrapped,
}

impl Protection {
    fn code(self) -> u8 {
        match self {
            Self::VaultKey => 1,
            Self::Wrapped => 2,
        }
    }

    fn from_code(code: u8) -> Result<Self, DecodeError> {
        match code {
            1 => Ok(Self::VaultKey),
            2 => Ok(Self::Wrapped),
            _ => Err(DecodeError::Malformed("key protection")),
        }
    }
}

/// The devices an item syncs to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Every enrolled device.
    AllDevices,
    /// The listed devices: at least one, and at most [`MAX_DEVICES`].
    Devices(BTreeSet<DeviceId>),
    /// Only this device. The item's entry goes into the log and the outbox like any other, so the
    /// chain other devices sync has no gap, and back ends store its sealed body and header. Its key
    /// is wrapped only to this device, with no recovery wrap, and the caller keeps that one wrap
    /// record on this device, so no other device or back end can open the item.
    ThisDevice(DeviceId),
}

impl Scope {
    /// Whether the item's key is wrapped beyond the device that wrote it, to other devices or to
    /// the recovery key: false only for [`Scope::ThisDevice`]. It decides where the key's wraps go,
    /// not which entries sync: every signed entry, a [`Scope::ThisDevice`] item's included, goes to
    /// the back ends, because later entries chain to it.
    pub fn leaves_device(&self) -> bool {
        !matches!(self, Self::ThisDevice(_))
    }

    /// The recipients of this scope that `narrower` leaves out: the devices, among those `log`
    /// holds, and the recovery key when this scope leaves the device and `narrower` does not. A
    /// narrowing deletes each one's wraps with [`WrapStore::remove_recipient`].
    pub fn removed_by(&self, narrower: &Scope, log: &Log) -> BTreeSet<Recipient> {
        let covers = |scope: &Scope, d: DeviceId| match scope {
            Scope::AllDevices => true,
            Scope::Devices(list) => list.contains(&d),
            Scope::ThisDevice(this) => *this == d,
        };
        let recovery = log.recovery_key().is_some() && self.leaves_device() && !narrower.leaves_device();
        let devices = log.devices().filter(|&d| covers(self, d) && !covers(narrower, d)).map(Recipient::Device);
        devices.chain(recovery.then_some(Recipient::Recovery)).collect()
    }

    fn check(&self) -> Result<(), ItemError> {
        match self {
            Self::Devices(list) if list.is_empty() => Err(ItemError::EmptyScope),
            Self::Devices(list) if list.len() > MAX_DEVICES => Err(ItemError::ScopeTooLarge),
            _ => Ok(()),
        }
    }

    fn write(&self, out: &mut Vec<u8>) {
        match self {
            Self::AllDevices => out.extend_from_slice(&[1, 0]),
            Self::Devices(list) => {
                // `check` keeps the list within MAX_DEVICES, which fits in a byte.
                out.extend_from_slice(&[2, list.len() as u8]);
                for d in list {
                    out.extend_from_slice(&d.0);
                }
            }
            Self::ThisDevice(d) => {
                out.extend_from_slice(&[3, 1]);
                out.extend_from_slice(&d.0);
            }
        }
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let kind = r.u8()?;
        let count = usize::from(r.u8()?);
        match (kind, count) {
            (1, 0) => Ok(Self::AllDevices),
            (2, 1..=MAX_DEVICES) => {
                let mut list = BTreeSet::new();
                let mut last: Option<DeviceId> = None;
                for _ in 0..count {
                    let d = DeviceId(r.array()?);
                    // One canonical form: ids in ascending order, no repeats.
                    if last.is_some_and(|l| l >= d) {
                        return Err(DecodeError::Malformed("scope"));
                    }
                    last = Some(d);
                    list.insert(d);
                }
                Ok(Self::Devices(list))
            }
            (3, 1) => Ok(Self::ThisDevice(DeviceId(r.array()?))),
            _ => Err(DecodeError::Malformed("scope")),
        }
    }
}

/// The fields of a sealed item that are not encrypted. The item's content is sealed with them as
/// associated data, with the vault, the item id, the writing device and its Lamport counter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemHeader {
    /// The item's class.
    pub class: Class,
    /// How the item key is protected.
    pub protection: Protection,
    /// The item key's generation; a narrowing starts a new one.
    pub generation: u32,
    /// The devices the item syncs to.
    pub scope: Scope,
    /// The versions of the item that this version replaces.
    pub basis: Basis,
}

impl ItemHeader {
    fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(2 + 6 + 1 + 4 + 2 + 16 * MAX_DEVICES + self.basis.encoded_len());
        out.extend_from_slice(&ITEM_FORMAT_VERSION.to_be_bytes());
        self.class.write(&mut out);
        out.push(self.protection.code());
        out.extend_from_slice(&self.generation.to_be_bytes());
        self.scope.write(&mut out);
        self.basis.write(&mut out);
        out
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let version = r.u16()?;
        if version != ITEM_FORMAT_VERSION {
            return Err(DecodeError::UnsupportedVersion(version));
        }
        let class = Class::read(r)?;
        let protection = Protection::from_code(r.u8()?)?;
        let generation = r.u32()?;
        let scope = Scope::read(r)?;
        if protection == Protection::VaultKey && scope != Scope::AllDevices {
            return Err(DecodeError::Malformed("key protection"));
        }
        let basis = Basis::read(r)?;
        Ok(Self { class, protection, generation, scope, basis })
    }
}

/// A sealed item body, split into its parts.
struct SealedItem<'a> {
    header: ItemHeader,
    /// The header's bytes, followed by the item key sealed under the vault key, if any: the
    /// content's associated data.
    prefix: &'a [u8],
    header_len: usize,
    sealed_key: Option<([u8; NONCE_LEN], [u8; KEY_LEN + TAG_LEN])>,
    nonce: [u8; NONCE_LEN],
    ciphertext: &'a [u8],
}

impl<'a> SealedItem<'a> {
    fn parse(body: &'a [u8]) -> Result<Self, DecodeError> {
        if body.len() > MAX_BODY {
            return Err(DecodeError::BodyTooLarge(u32::try_from(body.len()).unwrap_or(u32::MAX)));
        }
        let mut r = Reader::new(body);
        let header = ItemHeader::read(&mut r)?;
        let header_len = body.len() - r.rest_len();
        let sealed_key = match header.protection {
            Protection::VaultKey => Some((r.array()?, r.array()?)),
            Protection::Wrapped => None,
        };
        let prefix = &body[..body.len() - r.rest_len()];
        let nonce = r.array()?;
        let ciphertext = r.rest();
        if ciphertext.len() < TAG_LEN {
            return Err(DecodeError::Truncated);
        }
        Ok(Self { header, prefix, header_len, sealed_key, nonce, ciphertext })
    }
}

/// Reads the header of a sealed item body, after checking that the whole body has the form
/// [`seal_under_vault_key`] and [`seal_wrapped`] write. It refuses a body longer than [`MAX_BODY`]
/// before reading it. If the item key is sealed under the vault key, its 24-byte nonce and
/// 48-byte sealed key follow the header. The reader treats the bytes after the content's 24-byte
/// nonce as ciphertext, including its 16-byte tag. [`open_item`] authenticates the ciphertext.
pub fn read_item_header(body: &[u8]) -> Result<ItemHeader, DecodeError> {
    SealedItem::parse(body).map(|s| s.header)
}

/// The item version a body is sealed for: the vault, the item, the device that writes the version
/// and its Lamport counter, which go into the entry header too, and the versions it replaces,
/// which go into the body's unencrypted header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemContext {
    /// The vault.
    pub vault: VaultId,
    /// The item.
    pub item: ItemId,
    /// The device that writes the version and signs its entry.
    pub writer: DeviceId,
    /// The writer's Lamport counter for the item, the item's version.
    pub counter: u64,
    /// The versions of the item this version replaces, usually [`crate::ItemVersions::basis`].
    pub basis: Basis,
}

impl ItemContext {
    fn aad(&self, label: &[u8], tail: &[u8]) -> Vec<u8> {
        let mut aad = Vec::with_capacity(label.len() + 16 + 16 + 16 + 8 + tail.len());
        aad.extend_from_slice(label);
        aad.extend_from_slice(&self.vault.0);
        aad.extend_from_slice(&self.item.0);
        aad.extend_from_slice(&self.writer.0);
        aad.extend_from_slice(&self.counter.to_be_bytes());
        aad.extend_from_slice(tail);
        aad
    }
}

/// Seals `plaintext` as a version of an item whose scope is all enrolled devices, with its item
/// key sealed under the vault key in the body. The entry for it carries the zero wrap-set hash.
pub fn seal_under_vault_key(
    rng: &mut impl CryptoRng,
    vault_key: &VaultKey,
    context: &ItemContext,
    class: Class,
    generation: u32,
    item_key: &ItemKey,
    plaintext: &[u8],
) -> Result<Vec<u8>, ItemError> {
    let header = ItemHeader { class, protection: Protection::VaultKey, generation, scope: Scope::AllDevices, basis: context.basis.clone() };
    seal(rng, Some(vault_key), context, &header, item_key, plaintext)
}

/// Seals `plaintext` as a version of an item with `scope`, whose item key is wrapped to each
/// device of the scope (and the recovery key when the scope leaves the device) by
/// [`wrap_to_scope`]. The entry for it carries [`wrap_set_hash`] of those wraps.
pub fn seal_wrapped(
    rng: &mut impl CryptoRng,
    context: &ItemContext,
    class: Class,
    generation: u32,
    scope: &Scope,
    item_key: &ItemKey,
    plaintext: &[u8],
) -> Result<Vec<u8>, ItemError> {
    scope.check()?;
    let header = ItemHeader { class, protection: Protection::Wrapped, generation, scope: scope.clone(), basis: context.basis.clone() };
    seal(rng, None, context, &header, item_key, plaintext)
}

fn seal(
    rng: &mut impl CryptoRng,
    vault_key: Option<&VaultKey>,
    context: &ItemContext,
    header: &ItemHeader,
    item_key: &ItemKey,
    plaintext: &[u8],
) -> Result<Vec<u8>, ItemError> {
    header.class.check()?;
    let header_bytes = header.to_bytes();
    let key_section = if vault_key.is_some() { NONCE_LEN + KEY_LEN + TAG_LEN } else { 0 };
    let len = header_bytes.len() + key_section + NONCE_LEN + plaintext.len() + TAG_LEN;
    if len > MAX_BODY {
        return Err(ItemError::BodyTooLarge(len));
    }
    let mut body = Zeroizing::new(Vec::with_capacity(len));
    body.extend_from_slice(&header_bytes);
    if let Some(vault_key) = vault_key {
        let nonce = random_nonce(rng);
        let mut sealed = Zeroizing::new([0u8; KEY_LEN + TAG_LEN]);
        sealed[..KEY_LEN].copy_from_slice(&item_key.0[..]);
        let aad = context.aad(ITEM_KEY_CONTEXT, &header_bytes);
        let (data, tag) = sealed.split_at_mut(KEY_LEN);
        tag.copy_from_slice(&seal_in_place(&vault_key.item_key_wrapping_key(), &nonce, &aad, data)?);
        body.extend_from_slice(&nonce);
        body.extend_from_slice(&sealed[..]);
    }
    let aad = context.aad(CONTENT_CONTEXT, &body);
    let nonce = random_nonce(rng);
    body.extend_from_slice(&nonce);
    let start = body.len();
    body.extend_from_slice(plaintext);
    let tag = seal_in_place(&item_key.0, &nonce, &aad, &mut body[start..])?;
    body.extend_from_slice(&tag);
    Ok(std::mem::take(&mut *body))
}

/// A nonce built from the caller's `CryptoRng` alone, eight bytes per word, with no fixed bytes
/// in it at any point.
fn random_nonce(rng: &mut impl CryptoRng) -> [u8; NONCE_LEN] {
    const _: () = assert!(NONCE_LEN.is_multiple_of(8));
    let words: [u64; NONCE_LEN / 8] = std::array::from_fn(|_| rng.next_u64());
    std::array::from_fn(|i| words[i / 8].to_le_bytes()[i % 8])
}

fn seal_in_place(key: &[u8; KEY_LEN], nonce: &[u8; NONCE_LEN], aad: &[u8], data: &mut [u8]) -> Result<[u8; TAG_LEN], ItemError> {
    let cipher = XChaCha20Poly1305::new_from_slice(key).map_err(|_| ItemError::Seal)?;
    let tag = cipher.encrypt_inout_detached(&XNonce::from(*nonce), aad, data.into()).map_err(|_| ItemError::Seal)?;
    let mut out = [0u8; TAG_LEN];
    out.copy_from_slice(&tag);
    Ok(out)
}

fn open_in_place(key: &[u8; KEY_LEN], nonce: &[u8; NONCE_LEN], aad: &[u8], data: &mut [u8], tag: &[u8]) -> Result<(), ItemError> {
    let cipher = XChaCha20Poly1305::new_from_slice(key).map_err(|_| ItemError::Open)?;
    let tag = Tag::try_from(tag).map_err(|_| ItemError::Open)?;
    cipher.decrypt_inout_detached(&XNonce::from(*nonce), aad, data.into(), &tag).map_err(|_| ItemError::Open)
}

/// Who a wrap record wraps an item key to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Recipient {
    /// A device in the vault, by the wrap key its device-add entry carries.
    Device(DeviceId),
    /// The vault's recovery key.
    Recovery,
}

impl Recipient {
    fn code(self) -> u8 {
        match self {
            Self::Device(_) => 1,
            Self::Recovery => 2,
        }
    }

    fn id(self) -> [u8; 16] {
        match self {
            Self::Device(d) => d.0,
            Self::Recovery => [0; 16],
        }
    }
}

/// What a wrap of `item`'s key of `generation` to `recipient` is for: the subject in the wrap's
/// header, so that a wrap cannot be moved to another item, generation or recipient kind.
fn wrap_subject(item: ItemId, generation: u32, recipient: Recipient) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_derive_key(WRAP_SUBJECT_CONTEXT);
    hasher.update(&item.0);
    hasher.update(&generation.to_be_bytes());
    hasher.update(&[recipient.code()]);
    hasher.update(&recipient.id());
    *hasher.finalize().as_bytes()
}

/// One item key, of one key generation, wrapped to one recipient and signed by the device that
/// wrote it. A key-wrap store keeps these apart from the log; the item's log entry carries the
/// hash of the set of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrapRecord {
    vault: VaultId,
    item: ItemId,
    generation: u32,
    recipient: Recipient,
    writer: DeviceId,
    wrap: Wrap,
    signature: [u8; SIGNATURE_LEN],
}

impl WrapRecord {
    /// The vault.
    pub fn vault(&self) -> VaultId {
        self.vault
    }

    /// The item whose key is wrapped.
    pub fn item(&self) -> ItemId {
        self.item
    }

    /// The key generation.
    pub fn generation(&self) -> u32 {
        self.generation
    }

    /// Who the key is wrapped to.
    pub fn recipient(&self) -> Recipient {
        self.recipient
    }

    /// The device that wrote and signed the record.
    pub fn writer(&self) -> DeviceId {
        self.writer
    }

    /// The wrap.
    pub fn wrap(&self) -> &Wrap {
        &self.wrap
    }

    fn signed_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(WRAP_RECORD_LEN);
        out.extend_from_slice(&ITEM_FORMAT_VERSION.to_be_bytes());
        out.extend_from_slice(&self.vault.0);
        out.extend_from_slice(&self.item.0);
        out.extend_from_slice(&self.generation.to_be_bytes());
        out.push(self.recipient.code());
        out.extend_from_slice(&self.recipient.id());
        out.extend_from_slice(&self.writer.0);
        out.extend_from_slice(&self.wrap.to_bytes());
        out
    }

    fn signed_message(signed: &[u8]) -> Vec<u8> {
        let mut message = Vec::with_capacity(WRAP_RECORD_SIGNATURE_CONTEXT.len() + signed.len());
        message.extend_from_slice(WRAP_RECORD_SIGNATURE_CONTEXT);
        message.extend_from_slice(signed);
        message
    }

    /// Whether `key` made the record's signature, under the strict rules of
    /// `VerifyingKey::verify_strict`.
    pub fn signed_by(&self, key: &VerifyingKey) -> bool {
        let message = Self::signed_message(&self.signed_bytes());
        key.verify_strict(&message, &Signature::from_bytes(&self.signature)).is_ok()
    }

    /// The record's byte form: its fields, the wrap, then the signature.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = self.signed_bytes();
        out.extend_from_slice(&self.signature);
        out
    }

    /// Reads a record written by [`Self::to_bytes`]. The bytes must hold exactly one record. The
    /// signature is not checked here; [`check_wraps`] checks it against the writer's key in the
    /// log.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(bytes);
        let version = r.u16()?;
        if version != ITEM_FORMAT_VERSION {
            return Err(DecodeError::UnsupportedVersion(version));
        }
        let vault = VaultId(r.array()?);
        let item = ItemId(r.array()?);
        let generation = r.u32()?;
        let code = r.u8()?;
        let id: [u8; 16] = r.array()?;
        let recipient = match code {
            1 => Recipient::Device(DeviceId(id)),
            2 if id == [0; 16] => Recipient::Recovery,
            _ => return Err(DecodeError::Malformed("wrap recipient")),
        };
        let writer = DeviceId(r.array()?);
        let wrap = Wrap::from_bytes(r.take(WRAP_LEN)?).map_err(|_| DecodeError::Malformed("wrap"))?;
        let signature = r.array()?;
        r.finish()?;
        Ok(Self { vault, item, generation, recipient, writer, wrap, signature })
    }
}

/// The device writing wrap records, and the vault's epoch it writes them in.
pub struct Writer<'a> {
    /// The log as the writing device has verified it.
    pub log: &'a Log,
    /// The writing device.
    pub device: DeviceId,
    /// Its signing key, which the log holds as its key.
    pub signing_key: &'a SigningKey,
    /// The vault's current epoch.
    pub epoch: u64,
}

/// Wraps `item_key`, of `generation`, to every device of `scope` and, when the scope leaves the
/// device, to the recovery key. The recipients' keys come only from the log: the wrap keys of
/// verified device-add entries and the recovery-key entry the vault was created with. A scope of
/// [`Scope::AllDevices`] wraps to every device the log holds.
pub fn wrap_to_scope(
    rng: &mut impl CryptoRng,
    writer: &Writer<'_>,
    item: ItemId,
    generation: u32,
    scope: &Scope,
    item_key: &ItemKey,
) -> Result<Vec<WrapRecord>, ItemError> {
    scope.check()?;
    let log = writer.log;
    if log.device_key(writer.device) != Some(&writer.signing_key.verifying_key()) {
        return Err(ItemError::UnknownDevice(writer.device));
    }
    if matches!(scope, Scope::ThisDevice(d) if *d != writer.device) {
        return Err(ItemError::NotTheWritingDevice);
    }
    let devices: Vec<DeviceId> = match scope {
        Scope::AllDevices => log.devices().collect(),
        Scope::Devices(list) => list.iter().copied().collect(),
        Scope::ThisDevice(d) => vec![*d],
    };
    let mut recipients = Vec::with_capacity(devices.len() + 1);
    for d in devices {
        recipients.push((Recipient::Device(d), log.device_wrap_key(d).ok_or(ItemError::UnknownDevice(d))?));
    }
    if scope.leaves_device() {
        recipients.push((Recipient::Recovery, log.recovery_key().ok_or(ItemError::NoRecoveryKey)?));
    }
    let mut records = Vec::with_capacity(recipients.len());
    for (recipient, key) in recipients {
        records.push(wrap_one(rng, writer, item, generation, recipient, key, item_key)?);
    }
    Ok(records)
}

fn wrap_one(
    rng: &mut impl CryptoRng,
    writer: &Writer<'_>,
    item: ItemId,
    generation: u32,
    recipient: Recipient,
    key: &WrapPublicKey,
    item_key: &ItemKey,
) -> Result<WrapRecord, ItemError> {
    let vault = writer.log.vault();
    let context = Context { vault: vault.0, epoch: writer.epoch, recipient: recipient.id(), subject: wrap_subject(item, generation, recipient) };
    let wrap = craft_keywrap::wrap(rng, key, &context, &item_key.0).map_err(ItemError::Wrap)?;
    let mut record = WrapRecord { vault, item, generation, recipient, writer: writer.device, wrap, signature: [0; SIGNATURE_LEN] };
    record.signature = writer.signing_key.sign(&WrapRecord::signed_message(&record.signed_bytes())).to_bytes();
    Ok(record)
}

/// The hash of a set of wrap records, which an item's log entry carries. It does not depend on
/// the order of `records`.
pub fn wrap_set_hash(records: &[WrapRecord]) -> EntryHash {
    let mut encoded: Vec<Vec<u8>> = records.iter().map(WrapRecord::to_bytes).collect();
    encoded.sort_unstable();
    let mut hasher = blake3::Hasher::new_derive_key(WRAP_SET_CONTEXT);
    hasher.update(&(encoded.len() as u64).to_be_bytes());
    for bytes in &encoded {
        hasher.update(bytes);
    }
    EntryHash(*hasher.finalize().as_bytes())
}

/// Checks that `entry` is an item entry that `log` holds.
pub(crate) fn check_held(log: &Log, entry: &Entry) -> Result<(), ItemError> {
    let header = entry.header();
    if header.kind != EntryKind::Item {
        return Err(ItemError::NotAnItem);
    }
    if header.vault != log.vault() || log.hash_at(header.sequence) != Some(entry.hash()) {
        return Err(ItemError::NotInLog);
    }
    Ok(())
}

/// Checks the wrap records fetched for `entry`, an item entry that `log` holds, against the
/// entry and its sealed body:
///
/// - for a key under the vault key, there are no records and the entry's wrap-set hash is zero;
/// - otherwise there are at most [`MAX_DEVICES`] + 1 records, checked before they are hashed;
/// - the records hash to the entry's wrap-set hash, each is for the entry's vault, item
///   and key generation, written and signed by the entry's device, and names one recipient once;
/// - each record wraps to the key the log holds for its recipient, with the subject of its item,
///   generation and recipient;
/// - an item scoped to one device names the device that wrote the entry;
/// - the recipients are the scope's devices (for [`Scope::AllDevices`], at least every device
///   added before the entry, and only devices in the vault), and the recovery key exactly when
///   the scope leaves the device.
pub fn check_wraps(log: &Log, entry: &Entry, wraps: &[WrapRecord]) -> Result<ItemHeader, ItemError> {
    check_held(log, entry)?;
    let header = entry.header();
    let item = SealedItem::parse(entry.body()).map_err(ItemError::Decode)?.header;
    if item.protection == Protection::VaultKey {
        return if header.wrap_set == EntryHash::ZERO && wraps.is_empty() { Ok(item) } else { Err(ItemError::WrapSetMismatch) };
    }
    if wraps.len() > MAX_DEVICES + 1 {
        return Err(ItemError::TooManyWraps(wraps.len()));
    }
    if wrap_set_hash(wraps) != header.wrap_set {
        return Err(ItemError::WrapSetMismatch);
    }
    if matches!(item.scope, Scope::ThisDevice(d) if d != header.device) {
        return Err(ItemError::NotTheWritingDevice);
    }
    let writer_key = log.device_key(header.device).ok_or(ItemError::UnknownDevice(header.device))?;
    let mut recipients = BTreeSet::new();
    for w in wraps {
        if w.vault != log.vault() || w.item != header.item || w.generation != item.generation || w.writer != header.device {
            return Err(ItemError::WrapNotForEntry);
        }
        if !w.signed_by(writer_key) {
            return Err(ItemError::BadWrapSignature);
        }
        if !recipients.insert(w.recipient) {
            return Err(ItemError::DuplicateRecipient);
        }
        let fingerprint = match w.recipient {
            Recipient::Device(d) => log.device_wrap_key(d).ok_or(ItemError::RecipientOutsideScope)?.fingerprint(),
            Recipient::Recovery => log.recovery_key().ok_or(ItemError::RecipientOutsideScope)?.fingerprint(),
        };
        let h = w.wrap.header();
        if h.vault != log.vault().0
            || h.recipient != w.recipient.id()
            || h.fingerprint != fingerprint
            || h.subject != wrap_subject(header.item, item.generation, w.recipient)
        {
            return Err(ItemError::WrapKeyMismatch);
        }
    }
    let devices: BTreeSet<DeviceId> = recipients
        .iter()
        .filter_map(|r| match r {
            Recipient::Device(d) => Some(*d),
            Recipient::Recovery => None,
        })
        .collect();
    let required: BTreeSet<DeviceId> = match &item.scope {
        Scope::AllDevices => log.devices().filter(|&d| log.device_added_at(d).is_some_and(|at| at < header.sequence)).collect(),
        Scope::Devices(list) => list.clone(),
        Scope::ThisDevice(d) => BTreeSet::from([*d]),
    };
    if let Some(&missing) = required.difference(&devices).next() {
        return Err(ItemError::RecipientMissing(Recipient::Device(missing)));
    }
    if !matches!(item.scope, Scope::AllDevices) && devices != required {
        return Err(ItemError::RecipientOutsideScope);
    }
    match (item.scope.leaves_device(), recipients.contains(&Recipient::Recovery)) {
        (true, false) => Err(ItemError::RecipientMissing(Recipient::Recovery)),
        (false, true) => Err(ItemError::RecipientOutsideScope),
        _ => Ok(item),
    }
}

/// Who is opening an item.
pub enum Holder<'a> {
    /// A device in the vault, with its wrapping key pair.
    Device(DeviceId, &'a WrapSecretKey),
    /// The holder of the recovery key, with the key pair the recovery key derives.
    Recovery(&'a WrapSecretKey),
}

/// What [`open_item`] needs besides the entry and its wraps.
pub struct Opener<'a> {
    /// The log as this device has verified it.
    pub log: &'a Log,
    /// Who is opening.
    pub holder: Holder<'a>,
    /// The vault key, for items whose key is under it.
    pub vault_key: Option<&'a VaultKey>,
    /// The oldest epoch whose wraps are accepted.
    pub min_epoch: u64,
}

/// An opened item version.
pub struct OpenedItem {
    /// The item's header.
    pub header: ItemHeader,
    /// The item's content, zeroed when dropped.
    pub plaintext: Zeroizing<Vec<u8>>,
    /// The item key, for sealing the next version under the same generation.
    pub key: ItemKey,
}

impl fmt::Debug for OpenedItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenedItem").field("header", &self.header).finish_non_exhaustive()
    }
}

/// Opens an item entry that `opener.log` holds, with the wrap records fetched for it. The wraps
/// are checked with [`check_wraps`] first, so a record the writer did not commit to, or one made
/// to a key the log does not hold, is refused before anything is opened. A secret item whose
/// [`Access`] rule needs the user's presence is then refused with
/// [`ItemError::PresenceNeeded`]; [`open_secret`] opens it.
pub fn open_item(opener: &Opener<'_>, entry: &Entry, wraps: &[WrapRecord]) -> Result<OpenedItem, ItemError> {
    open_checked(opener, entry, wraps, false)
}

/// Opens an item entry as [`open_item`] does, with a [`Grant`] for that entry, which lets it open
/// a secret item whose rule needs the user's presence. A grant given for another entry is refused
/// before anything is checked or opened, and a grant opens one version once.
pub fn open_secret(opener: &Opener<'_>, entry: &Entry, wraps: &[WrapRecord], grant: Grant) -> Result<OpenedItem, ItemError> {
    if grant.entry != entry.hash() {
        return Err(ItemError::GrantNotForEntry);
    }
    open_checked(opener, entry, wraps, true)
}

fn open_checked(opener: &Opener<'_>, entry: &Entry, wraps: &[WrapRecord], granted: bool) -> Result<OpenedItem, ItemError> {
    let log = opener.log;
    let checked = check_wraps(log, entry, wraps)?;
    if checked.class.needs_grant() && !granted {
        return Err(ItemError::PresenceNeeded);
    }
    let sealed = SealedItem::parse(entry.body()).map_err(ItemError::Decode)?;
    let header = entry.header();
    let context =
        ItemContext { vault: log.vault(), item: header.item, writer: header.device, counter: header.counter, basis: sealed.header.basis.clone() };
    let key = match sealed.sealed_key {
        Some((nonce, mut wrapped)) => {
            let vault_key = opener.vault_key.ok_or(ItemError::NoVaultKey)?;
            let aad = context.aad(ITEM_KEY_CONTEXT, &sealed.prefix[..sealed.header_len]);
            let (data, tag) = wrapped.split_at_mut(KEY_LEN);
            let opened = open_in_place(&vault_key.item_key_wrapping_key(), &nonce, &aad, data, tag);
            let mut key = Zeroizing::new([0u8; KEY_LEN]);
            key.copy_from_slice(data);
            zeroize::Zeroize::zeroize(&mut wrapped);
            opened?;
            ItemKey(key)
        }
        None => {
            let (recipient, secret) = match opener.holder {
                Holder::Device(d, secret) => (Recipient::Device(d), secret),
                Holder::Recovery(secret) => (Recipient::Recovery, secret),
            };
            let wrap = wraps.iter().find(|w| w.recipient == recipient).ok_or(ItemError::NotARecipient)?;
            let expected = Expected {
                vault: log.vault().0,
                min_epoch: opener.min_epoch,
                recipient: recipient.id(),
                subject: wrap_subject(header.item, sealed.header.generation, recipient),
            };
            ItemKey(craft_keywrap::unwrap(secret, &wrap.wrap, &expected).map_err(ItemError::Unwrap)?)
        }
    };
    let (data, tag) = sealed.ciphertext.split_at(sealed.ciphertext.len() - TAG_LEN);
    let mut plaintext = Zeroizing::new(data.to_vec());
    let aad = context.aad(CONTENT_CONTEXT, sealed.prefix);
    open_in_place(&key.0, &sealed.nonce, &aad, &mut plaintext, tag)?;
    Ok(OpenedItem { header: sealed.header, plaintext, key })
}

/// The wrap records a device keeps: one set per item version, found by the item and the wrap-set
/// hash its entry carries. Every version keeps its own set, so a later version of the same key
/// generation, whose wraps differ, does not replace an earlier one's. A store holds the records of
/// one vault. It holds sets the caller has checked with [`check_wraps`]; it does no I/O.
///
/// The store remembers the item and hash of every set that [`Self::remove_recipient`] or
/// [`Self::remove_item`] deleted records from and of every set given to [`Self::remove_set`],
/// 48 bytes each, and refuses to take that set again. For the first two, the removal and refusal cover the affected sets the store holds at the time of the call.
/// A caller that has not loaded every set for the item uses [`Self::restore_removed`] to mark
/// each set the narrowing removes before or instead of loading it, using the item and the
/// wrap-set hash its entry carries.
/// A caller that keeps the store across restarts saves [`Self::removed_sets`] with the records and
/// passes each one to [`Self::restore_removed`] when it rebuilds the store.
#[derive(Clone, Debug)]
pub struct WrapStore {
    vault: VaultId,
    sets: BTreeMap<(ItemId, EntryHash), Vec<WrapRecord>>,
    removed: BTreeSet<(ItemId, EntryHash)>,
}

impl WrapStore {
    /// An empty store for the records of `vault`.
    pub fn new(vault: VaultId) -> Self {
        Self { vault, sets: BTreeMap::new(), removed: BTreeSet::new() }
    }

    /// The vault whose records the store holds.
    pub fn vault(&self) -> VaultId {
        self.vault
    }

    /// Keeps the wrap set of a version of `item` and returns its [`wrap_set_hash`], under which
    /// [`Self::wraps`] finds it. A set with the same hash replaces the one held. It refuses a set
    /// with a record for another vault or item ([`ItemError::WrapNotForEntry`]), and a set that a
    /// removal deleted records from ([`ItemError::WrapSetRemoved`]), so a copy taken before the
    /// removal does not bring the deleted records back.
    pub fn insert(&mut self, item: ItemId, wraps: Vec<WrapRecord>) -> Result<EntryHash, ItemError> {
        if wraps.iter().any(|w| w.vault != self.vault || w.item != item) {
            return Err(ItemError::WrapNotForEntry);
        }
        let hash = wrap_set_hash(&wraps);
        if self.removed.contains(&(item, hash)) {
            return Err(ItemError::WrapSetRemoved);
        }
        self.sets.insert((item, hash), wraps);
        Ok(hash)
    }

    /// The records of the version of `item` whose entry carries `wrap_set`; empty when the store
    /// holds no such set.
    pub fn wraps(&self, item: ItemId, wrap_set: EntryHash) -> &[WrapRecord] {
        self.sets.get(&(item, wrap_set)).map_or(&[], Vec::as_slice)
    }

    /// Deletes each wrap set the store currently holds for `item` that contains a record for
    /// `recipient`, across all key generations, and returns the number of `recipient`'s records
    /// it deleted. A partial set would fail to match its entry's wrap-set hash. The store deletes
    /// the whole set, which prevents anyone from opening that version from the store.
    /// [`Self::insert`] refuses the sets this call deleted.
    ///
    /// A narrowing calls for this removal for each recipient [`Scope::removed_by`] lists. A caller
    /// that has not loaded every set for the item uses [`Self::restore_removed`] to mark each set
    /// the narrowing removes before or instead of loading it, using the item and the wrap-set hash
    /// its entry carries.
    pub fn remove_recipient(&mut self, item: ItemId, recipient: Recipient) -> usize {
        let mut removed = 0;
        let pruned = &mut self.removed;
        self.sets.retain(|&(i, hash), set| {
            let held = if i == item { set.iter().filter(|w| w.recipient == recipient).count() } else { 0 };
            if held > 0 {
                removed += held;
                pruned.insert((i, hash));
            }
            held == 0
        });
        removed
    }

    /// Deletes the records of the version of `item` whose entry carries `wrap_set`, as a delete
    /// entry does for each version it removes while later versions of the item stay, and returns
    /// how many it deleted. [`Self::insert`] refuses the set from then on, also when the store did
    /// not hold it, so a copy fetched later does not bring it back. The zero hash, which a version
    /// under the vault key carries, names no set. The caller removes a set only when no version it
    /// keeps carries the same wrap-set hash.
    pub fn remove_set(&mut self, item: ItemId, wrap_set: EntryHash) -> usize {
        if wrap_set == EntryHash::ZERO { 0 } else { self.restore_removed(item, wrap_set) }
    }

    /// Deletes every wrap set of `item` and returns how many records it deleted. Versions sealed
    /// with [`seal_wrapped`] can no longer be opened from the store; versions sealed with
    /// [`seal_under_vault_key`] have no wrap records and still open with the vault key while their
    /// bodies are available. [`Self::insert`] refuses the deleted sets again.
    pub fn remove_item(&mut self, item: ItemId) -> usize {
        let mut removed = 0;
        let pruned = &mut self.removed;
        self.sets.retain(|&(i, hash), set| {
            if i == item {
                removed += set.len();
                pruned.insert((i, hash));
            }
            i != item
        });
        removed
    }

    /// The item and wrap-set hash of every set a removal deleted records from, for the caller to
    /// save with the store.
    pub fn removed_sets(&self) -> impl Iterator<Item = (ItemId, EntryHash)> + '_ {
        self.removed.iter().copied()
    }

    /// Marks the set of `item` with `wrap_set` as removed, as [`Self::removed_sets`] listed it
    /// before a restart: deletes the records held under it, if any, and refuses that set from now
    /// on. Returns how many records it deleted.
    pub fn restore_removed(&mut self, item: ItemId, wrap_set: EntryHash) -> usize {
        self.removed.insert((item, wrap_set));
        self.sets.remove(&(item, wrap_set)).map_or(0, |set| set.len())
    }

    /// The number of records.
    pub fn len(&self) -> usize {
        self.sets.values().map(Vec::len).sum()
    }

    /// Whether the store holds no record.
    pub fn is_empty(&self) -> bool {
        self.sets.values().all(Vec::is_empty)
    }
}

/// Why an item could not be sealed, wrapped or opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemError {
    /// The sealed body would be longer than [`MAX_BODY`] bytes.
    BodyTooLarge(usize),
    /// A device-list scope names no device.
    EmptyScope,
    /// A device-list scope names more than [`MAX_DEVICES`] devices.
    ScopeTooLarge,
    /// A device is not in the vault: a device of the scope, or the writer.
    UnknownDevice(DeviceId),
    /// The scope leaves the device, and the vault has no recovery key yet.
    NoRecoveryKey,
    /// The entry is not an item entry.
    NotAnItem,
    /// The log does not hold the entry.
    NotInLog,
    /// The sealed body could not be read.
    Decode(DecodeError),
    /// The wrap records do not hash to the entry's wrap-set hash, or a key under the vault key
    /// came with wrap records or a wrap-set hash.
    WrapSetMismatch,
    /// More wrap records were supplied than an item can have: one for each of [`MAX_DEVICES`]
    /// devices and one for the recovery key. They are refused before any is read.
    TooManyWraps(usize),
    /// A wrap record is for another vault, item or key generation, or was written by a device
    /// other than the entry's.
    WrapNotForEntry,
    /// A wrap record's signature does not verify against the writer's key.
    BadWrapSignature,
    /// The key-wrap store deleted records from this wrap set and does not take it again.
    WrapSetRemoved,
    /// Two wrap records name the same recipient.
    DuplicateRecipient,
    /// A wrap is not made to the key the log holds for its recipient, or names another vault,
    /// recipient or subject.
    WrapKeyMismatch,
    /// A wrap names a recipient outside the item's scope.
    RecipientOutsideScope,
    /// An item scoped to one device names a device other than the one that writes it.
    NotTheWritingDevice,
    /// A recipient that the item's scope needs has no wrap.
    RecipientMissing(Recipient),
    /// The item key is under the vault key, and no vault key was given.
    NoVaultKey,
    /// The holder has no wrap of the item key.
    NotARecipient,
    /// The holder's wrap did not unwrap.
    Unwrap(UnwrapError),
    /// The item key could not be wrapped.
    Wrap(WrapError),
    /// Sealing failed.
    Seal,
    /// The item key or the content did not open: it was changed, or sealed for another item,
    /// version or vault key.
    Open,
    /// A secret item's grace period is 0 or longer than [`MAX_GRACE_MS`] milliseconds.
    BadGrace(u32),
    /// The secret item needs the user's presence: there is no confirmation of it within the
    /// item's grace period, the item has none, or the version is older than the newest one the
    /// presence gate has been given.
    PresenceNeeded,
    /// The grant was given for another entry.
    GrantNotForEntry,
}

impl fmt::Display for ItemError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BodyTooLarge(n) => write!(f, "the sealed item would be {n} bytes, more than {MAX_BODY} allowed"),
            Self::EmptyScope => f.write_str("the scope names no device"),
            Self::ScopeTooLarge => write!(f, "the scope names more than {MAX_DEVICES} devices"),
            Self::UnknownDevice(_) => f.write_str("the device is not in the vault"),
            Self::NoRecoveryKey => f.write_str("the vault has no recovery key"),
            Self::NotAnItem => f.write_str("the entry is not an item"),
            Self::NotInLog => f.write_str("the log does not hold the entry"),
            Self::Decode(e) => write!(f, "the sealed item could not be read: {e}"),
            Self::WrapSetMismatch => f.write_str("the wraps are not the ones the entry commits to"),
            Self::TooManyWraps(n) => write!(f, "{n} wrap records were supplied, more than an item can have"),
            Self::WrapNotForEntry => f.write_str("a wrap record is for another vault, item, generation or writer"),
            Self::BadWrapSignature => f.write_str("a wrap record's signature does not verify"),
            Self::WrapSetRemoved => f.write_str("records were deleted from this wrap set, and it is not kept again"),
            Self::DuplicateRecipient => f.write_str("two wrap records name the same recipient"),
            Self::WrapKeyMismatch => f.write_str("a wrap is not made to the key the vault holds for its recipient"),
            Self::RecipientOutsideScope => f.write_str("a wrap names a recipient outside the item's scope"),
            Self::NotTheWritingDevice => f.write_str("an item scoped to one device names another device than the writer"),
            Self::RecipientMissing(_) => f.write_str("a recipient in the item's scope has no wrap"),
            Self::NoVaultKey => f.write_str("the item key is under the vault key, which is not available"),
            Self::NotARecipient => f.write_str("the item key is not wrapped to this holder"),
            Self::Unwrap(e) => write!(f, "the item key did not unwrap: {e}"),
            Self::Wrap(e) => write!(f, "{e}"),
            Self::Seal => f.write_str("the item could not be sealed"),
            Self::Open => f.write_str("the item did not open"),
            Self::BadGrace(ms) => write!(f, "a grace period of {ms} ms is not between 1 and {MAX_GRACE_MS} ms"),
            Self::PresenceNeeded => f.write_str("the secret needs the user's presence"),
            Self::GrantNotForEntry => f.write_str("the grant is for another entry"),
        }
    }
}

impl std::error::Error for ItemError {}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use rand_core::{TryCryptoRng, TryRng};

    use super::*;
    use crate::entry::EntryDraft;

    struct TestRng(blake3::OutputReader);

    impl TryRng for TestRng {
        type Error = Infallible;

        fn try_next_u32(&mut self) -> Result<u32, Infallible> {
            let mut b = [0u8; 4];
            self.0.fill(&mut b);
            Ok(u32::from_le_bytes(b))
        }

        fn try_next_u64(&mut self) -> Result<u64, Infallible> {
            let mut b = [0u8; 8];
            self.0.fill(&mut b);
            Ok(u64::from_le_bytes(b))
        }

        fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Infallible> {
            self.0.fill(dst);
            Ok(())
        }
    }

    impl TryCryptoRng for TestRng {}

    fn rng() -> TestRng {
        TestRng(blake3::Hasher::new_derive_key("craft-vault item tests").finalize_xof())
    }

    const VAULT: VaultId = VaultId([0xA5; 16]);
    const ITEM: ItemId = ItemId([0x11; 16]);

    fn sign_next(log: &Log, device: DeviceId, key: &SigningKey, draft: &EntryDraft) -> Entry {
        let (sequence, previous) = log.head().map_or((0, EntryHash::ZERO), |h| (h.sequence + 1, h.hash));
        Entry::sign(log.vault(), sequence, previous, device, key, draft)
    }

    /// A record for `device`'s wrap of the item key, written and signed by `device`, whose wrap is
    /// made with `context` to `to`, as a writer that builds its wraps wrongly would.
    fn crafted(device: DeviceId, signing_key: &SigningKey, to: &WrapPublicKey, context: &Context) -> WrapRecord {
        let wrap = craft_keywrap::wrap(&mut rng(), to, context, &[7; KEY_LEN]).unwrap();
        let recipient = Recipient::Device(device);
        let mut record = WrapRecord { vault: VAULT, item: ITEM, generation: 0, recipient, writer: device, wrap, signature: [0; 64] };
        record.signature = signing_key.sign(&WrapRecord::signed_message(&record.signed_bytes())).to_bytes();
        record
    }

    #[test]
    fn a_signed_wrap_whose_header_does_not_match_its_record_or_the_logs_key_is_refused() {
        let (a, b) = (DeviceId([1; 16]), DeviceId([2; 16]));
        let (a_key, b_key) = (SigningKey::from_bytes(&[1; 32]), SigningKey::from_bytes(&[2; 32]));
        let (a_wrap, b_wrap) = (WrapSecretKey::from_seed(&[1; 32]), WrapSecretKey::from_seed(&[2; 32]));
        let mut log = Log::new(VAULT, a, a_key.verifying_key());
        for (id, key, wrap) in [(a, &a_key, &a_wrap), (b, &b_key, &b_wrap)] {
            let add = sign_next(&log, a, &a_key, &EntryDraft::device_add(id, &key.verifying_key(), wrap.public_key(), 0));
            log.accept(&add).unwrap();
        }
        let scope = Scope::ThisDevice(b);
        let item_key = ItemKey::generate(&mut rng());
        let context = ItemContext { vault: VAULT, item: ITEM, writer: b, counter: 1, basis: Basis::default() };
        let good = Context { vault: VAULT.0, epoch: 0, recipient: b.0, subject: wrap_subject(ITEM, 0, Recipient::Device(b)) };
        let cases = [
            ("made to a's key", a_wrap.public_key(), good),
            ("another vault", b_wrap.public_key(), Context { vault: [0; 16], ..good }),
            ("another recipient", b_wrap.public_key(), Context { recipient: a.0, ..good }),
            ("another subject", b_wrap.public_key(), Context { subject: wrap_subject(ITEM, 1, Recipient::Device(b)), ..good }),
        ];
        for (name, to, wrap_context) in cases {
            let wraps = [crafted(b, &b_key, to, &wrap_context)];
            let body = seal_wrapped(&mut rng(), &context, Class::Secret(Access::Presence), 0, &scope, &item_key, b"x").unwrap();
            let entry = sign_next(&log, b, &b_key, &EntryDraft::item(ITEM, 1, wrap_set_hash(&wraps), body, 0).unwrap());
            log.accept(&entry).unwrap();
            assert_eq!(check_wraps(&log, &entry, &wraps), Err(ItemError::WrapKeyMismatch), "{name}");
        }
        let wraps = [crafted(b, &b_key, b_wrap.public_key(), &good)];
        let body = seal_wrapped(&mut rng(), &context, Class::Secret(Access::Presence), 0, &scope, &item_key, b"x").unwrap();
        let entry = sign_next(&log, b, &b_key, &EntryDraft::item(ITEM, 1, wrap_set_hash(&wraps), body, 0).unwrap());
        log.accept(&entry).unwrap();
        assert!(check_wraps(&log, &entry, &wraps).is_ok());
    }
}
