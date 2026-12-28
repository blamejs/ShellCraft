//! Wraps a 32-byte key to one device with single-shot HPKE in Base mode: X-Wing (ML-KEM-768 with
//! X25519) as the KEM, HKDF-SHA256 as the KDF and ChaCha20-Poly1305 as the AEAD.
//!
//! - [`SecretKey`] is a device's wrapping key pair, derived from a 32-byte seed that the caller
//!   keeps in its key store. [`PublicKey`] is the part other devices wrap to, and its
//!   [`Fingerprint`] names it.
//! - [`wrap`] seals a key to a public key under a [`Header`]: the wrap version, the vault, the
//!   epoch, the recipient, the recipient key's fingerprint and a subject that names what the key
//!   is for. The header is the HPKE associated data, so a wrap cannot be moved to another vault,
//!   recipient, subject or epoch without failing to open.
//! - [`unwrap`] checks the header against what the caller expects before it opens anything, and
//!   refuses a wrap from an older epoch than the caller allows.
//! - [`Wrap`] has a fixed-length byte form that callers sign and store. Its decoder refuses an
//!   unknown wrap version, a short record and trailing bytes.
//!
//! The crate does no I/O and reads no clock or system randomness: callers pass a [`CryptoRng`].
//! Secret seeds and unwrapped keys are zeroed when dropped.
//!
//! # Thread model and costs
//!
//! Every type is plain data owned by one thread at a time; nothing here spawns, blocks or locks.
//! [`wrap`] costs one X-Wing encapsulation (an ML-KEM-768 encapsulation and an X25519 key
//! agreement), an HKDF-SHA256 key schedule and a 32-byte ChaCha20-Poly1305 seal. [`unwrap`] costs
//! one decapsulation, the same key schedule and one open. Parsing a [`PublicKey`] checks the
//! ML-KEM key, and [`PublicKey::fingerprint`] hashes its 1,216 bytes with BLAKE3.

use std::fmt;

use hpke::aead::{AeadTag, ChaCha20Poly1305};
use hpke::kdf::HkdfSha256;
use hpke::kem::XWing;
use hpke::{Deserializable, Kem, OpModeR, OpModeS, Serializable};
use zeroize::{Zeroize, Zeroizing};

pub use rand_core::CryptoRng;

#[cfg(test)]
mod known_answer;

/// The wrap version this crate writes and reads: X-Wing, HKDF-SHA256 and ChaCha20-Poly1305.
pub const WRAP_VERSION: u16 = 1;

/// The length of a wrapped key, and of the seed of a [`SecretKey`], in bytes.
pub const KEY_LEN: usize = 32;

/// The length of a [`PublicKey`]'s byte form.
pub const PUBLIC_KEY_LEN: usize = 1216;

/// The length of the encapsulated key in a wrap.
pub const ENCAPPED_LEN: usize = 1120;

/// The length of the ChaCha20-Poly1305 tag in a wrap.
pub const TAG_LEN: usize = 16;

/// The length of a [`Header`]'s byte form.
pub const HEADER_LEN: usize = 2 + 16 + 8 + 16 + 32 + 32;

/// The length of a [`Wrap`]'s byte form.
pub const WRAP_LEN: usize = HEADER_LEN + ENCAPPED_LEN + KEY_LEN + TAG_LEN;

const INFO: &[u8] = b"craft-keywrap v1: X-Wing, HKDF-SHA256, ChaCha20-Poly1305";
const FINGERPRINT_CONTEXT: &str = "craft-keywrap public key fingerprint v1";

type PrivateKeyX = <XWing as Kem>::PrivateKey;
type PublicKeyX = <XWing as Kem>::PublicKey;
type EncappedKeyX = <XWing as Kem>::EncappedKey;

/// The BLAKE3 fingerprint of a [`PublicKey`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fingerprint(pub [u8; 32]);

/// A public key that keys are wrapped to.
#[derive(Clone)]
pub struct PublicKey {
    bytes: Box<[u8; PUBLIC_KEY_LEN]>,
    key: PublicKeyX,
    fingerprint: Fingerprint,
}

impl PublicKey {
    /// Reads a public key from its 1,216-byte form, and refuses one whose ML-KEM part is not a
    /// valid key.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, KeyError> {
        let array: [u8; PUBLIC_KEY_LEN] = bytes.try_into().map_err(|_| KeyError::Length(bytes.len()))?;
        let key = PublicKeyX::from_bytes(&array).map_err(|_| KeyError::Invalid)?;
        Ok(Self::new(Box::new(array), key))
    }

    fn new(bytes: Box<[u8; PUBLIC_KEY_LEN]>, key: PublicKeyX) -> Self {
        let fingerprint = Fingerprint(blake3::derive_key(FINGERPRINT_CONTEXT, &bytes[..]));
        Self { bytes, key, fingerprint }
    }

    /// The key's byte form.
    pub fn as_bytes(&self) -> &[u8; PUBLIC_KEY_LEN] {
        &self.bytes
    }

    /// The key's fingerprint.
    pub fn fingerprint(&self) -> Fingerprint {
        self.fingerprint
    }
}

impl PartialEq for PublicKey {
    fn eq(&self, other: &Self) -> bool {
        self.bytes == other.bytes
    }
}

impl Eq for PublicKey {}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PublicKey").field(&self.fingerprint).finish()
    }
}

/// A device's wrapping key pair. The seed and the private key are zeroed when it is dropped, and
/// its `Debug` form shows only the public key's fingerprint.
pub struct SecretKey {
    seed: Zeroizing<[u8; KEY_LEN]>,
    private: PrivateKeyX,
    public: PublicKey,
}

impl SecretKey {
    /// The key pair derived from `seed` with X-Wing's key derivation. The same seed always gives
    /// the same key pair.
    pub fn from_seed(seed: &[u8; KEY_LEN]) -> Self {
        let (private, public) = XWing::derive_keypair(seed);
        let mut bytes = Box::new([0u8; PUBLIC_KEY_LEN]);
        bytes.copy_from_slice(&public.to_bytes());
        Self { seed: Zeroizing::new(*seed), private, public: PublicKey::new(bytes, public) }
    }

    /// A new key pair from a random seed.
    pub fn generate(rng: &mut impl CryptoRng) -> Self {
        let mut seed = Zeroizing::new([0u8; KEY_LEN]);
        rng.fill_bytes(&mut seed[..]);
        Self::from_seed(&seed)
    }

    /// The seed, for the caller's key store.
    pub fn seed(&self) -> &[u8; KEY_LEN] {
        &self.seed
    }

    /// The public key.
    pub fn public_key(&self) -> &PublicKey {
        &self.public
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SecretKey").field(&self.public.fingerprint).finish()
    }
}

/// What a wrap is for, as the wrapping side states it. The recipient key's fingerprint comes from
/// the key the wrap is made to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Context {
    /// The vault.
    pub vault: [u8; 16],
    /// The vault's epoch when the wrap is made.
    pub epoch: u64,
    /// The recipient's id.
    pub recipient: [u8; 16],
    /// What the wrapped key is for, chosen by the caller, for example a hash of an item id and a
    /// key generation.
    pub subject: [u8; 32],
}

/// What the opening side expects of a wrap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Expected {
    /// The vault.
    pub vault: [u8; 16],
    /// The oldest epoch accepted; a wrap from an earlier epoch is refused.
    pub min_epoch: u64,
    /// This device's id.
    pub recipient: [u8; 16],
    /// What the wrapped key must be for.
    pub subject: [u8; 32],
}

/// The fields of a wrap that its HPKE seal authenticates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// The vault.
    pub vault: [u8; 16],
    /// The vault's epoch when the wrap was made.
    pub epoch: u64,
    /// The recipient's id.
    pub recipient: [u8; 16],
    /// The fingerprint of the key the wrap was made to.
    pub fingerprint: Fingerprint,
    /// What the wrapped key is for.
    pub subject: [u8; 32],
}

impl Header {
    /// The header's byte form, which starts with [`WRAP_VERSION`].
    pub fn to_bytes(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        let mut at = 0;
        let parts: [&[u8]; 6] =
            [&WRAP_VERSION.to_be_bytes(), &self.vault, &self.epoch.to_be_bytes(), &self.recipient, &self.fingerprint.0, &self.subject];
        for part in parts {
            out[at..at + part.len()].copy_from_slice(part);
            at += part.len();
        }
        out
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let version = u16::from_be_bytes(r.array()?);
        if version != WRAP_VERSION {
            return Err(DecodeError::UnsupportedVersion(version));
        }
        Ok(Self {
            vault: r.array()?,
            epoch: u64::from_be_bytes(r.array()?),
            recipient: r.array()?,
            fingerprint: Fingerprint(r.array()?),
            subject: r.array()?,
        })
    }
}

/// A key wrapped to one recipient: the header, the encapsulated key, and the sealed key with its
/// tag.
#[derive(Clone, PartialEq, Eq)]
pub struct Wrap {
    header: Header,
    encapped: Box<[u8; ENCAPPED_LEN]>,
    sealed: [u8; KEY_LEN + TAG_LEN],
}

impl Wrap {
    /// The header.
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// The wrap's byte form: the header, the encapsulated key, the sealed key and the tag.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(WRAP_LEN);
        out.extend_from_slice(&self.header.to_bytes());
        out.extend_from_slice(&self.encapped[..]);
        out.extend_from_slice(&self.sealed);
        out
    }

    /// Reads a wrap written by [`Self::to_bytes`]. The bytes must hold exactly one wrap of
    /// [`WRAP_VERSION`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader { bytes };
        let header = Header::read(&mut r)?;
        let encapped = Box::new(r.array()?);
        let sealed = r.array()?;
        if !r.bytes.is_empty() {
            return Err(DecodeError::TrailingBytes);
        }
        Ok(Self { header, encapped, sealed })
    }
}

impl fmt::Debug for Wrap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Wrap").field("header", &self.header).finish_non_exhaustive()
    }
}

/// Wraps `key` to `recipient` for `context`.
pub fn wrap(rng: &mut impl CryptoRng, recipient: &PublicKey, context: &Context, key: &[u8; KEY_LEN]) -> Result<Wrap, WrapError> {
    let header = Header {
        vault: context.vault,
        epoch: context.epoch,
        recipient: context.recipient,
        fingerprint: recipient.fingerprint,
        subject: context.subject,
    };
    let mut sealed = [0u8; KEY_LEN + TAG_LEN];
    sealed[..KEY_LEN].copy_from_slice(key);
    let result = hpke::single_shot_seal_inout_detached_with_rng::<ChaCha20Poly1305, HkdfSha256, XWing>(
        &OpModeS::Base,
        &recipient.key,
        INFO,
        (&mut sealed[..KEY_LEN]).into(),
        &header.to_bytes(),
        rng,
    );
    match result {
        Ok((encapped, tag)) => {
            sealed[KEY_LEN..].copy_from_slice(&tag.to_bytes());
            let mut encapped_bytes = Box::new([0u8; ENCAPPED_LEN]);
            encapped_bytes.copy_from_slice(&encapped.to_bytes());
            Ok(Wrap { header, encapped: encapped_bytes, sealed })
        }
        Err(_) => {
            sealed.zeroize();
            Err(WrapError)
        }
    }
}

/// Opens `wrap` with `secret`, after checking that its header matches `expected` and names
/// `secret`'s public key. The returned key is zeroed when dropped.
pub fn unwrap(secret: &SecretKey, wrap: &Wrap, expected: &Expected) -> Result<Zeroizing<[u8; KEY_LEN]>, UnwrapError> {
    let header = &wrap.header;
    if header.vault != expected.vault {
        return Err(UnwrapError::WrongVault);
    }
    if header.recipient != expected.recipient {
        return Err(UnwrapError::WrongRecipient);
    }
    if header.subject != expected.subject {
        return Err(UnwrapError::WrongSubject);
    }
    if header.epoch < expected.min_epoch {
        return Err(UnwrapError::StaleEpoch { epoch: header.epoch, min_epoch: expected.min_epoch });
    }
    if header.fingerprint != secret.public.fingerprint {
        return Err(UnwrapError::WrongKey);
    }
    let encapped = EncappedKeyX::from_bytes(&wrap.encapped[..]).map_err(|_| UnwrapError::Open)?;
    let tag = AeadTag::<ChaCha20Poly1305>::from_bytes(&wrap.sealed[KEY_LEN..]).map_err(|_| UnwrapError::Open)?;
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    key.copy_from_slice(&wrap.sealed[..KEY_LEN]);
    hpke::single_shot_open_inout_detached::<ChaCha20Poly1305, HkdfSha256, XWing>(
        &OpModeR::Base,
        &secret.private,
        &encapped,
        INFO,
        (&mut key[..]).into(),
        &header.to_bytes(),
        &tag,
    )
    .map_err(|_| UnwrapError::Open)?;
    Ok(key)
}

/// Why a public key could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyError {
    /// The bytes are not [`PUBLIC_KEY_LEN`] long.
    Length(usize),
    /// The bytes are not a valid X-Wing public key.
    Invalid,
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length(n) => write!(f, "a public key is {PUBLIC_KEY_LEN} bytes, not {n}"),
            Self::Invalid => f.write_str("the bytes are not a valid public key"),
        }
    }
}

impl std::error::Error for KeyError {}

/// Why bytes could not be read as a wrap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// The bytes end before the wrap does.
    Truncated,
    /// Bytes follow the end of the wrap.
    TrailingBytes,
    /// The wrap version is not one this crate reads.
    UnsupportedVersion(u16),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("the wrap ends early"),
            Self::TrailingBytes => f.write_str("bytes follow the end of the wrap"),
            Self::UnsupportedVersion(v) => write!(f, "wrap version {v} is not supported"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// The HPKE seal failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrapError;

impl fmt::Display for WrapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the key could not be wrapped")
    }
}

impl std::error::Error for WrapError {}

/// Why [`unwrap`] refused a wrap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnwrapError {
    /// The wrap is for another vault.
    WrongVault,
    /// The wrap is for another recipient.
    WrongRecipient,
    /// The wrap is for another subject.
    WrongSubject,
    /// The wrap is from an epoch before the oldest one accepted.
    StaleEpoch {
        /// The wrap's epoch.
        epoch: u64,
        /// The oldest epoch accepted.
        min_epoch: u64,
    },
    /// The wrap was made to another public key.
    WrongKey,
    /// The wrap did not open: it was changed, or made with other associated data.
    Open,
}

impl fmt::Display for UnwrapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongVault => f.write_str("the wrap is for another vault"),
            Self::WrongRecipient => f.write_str("the wrap is for another recipient"),
            Self::WrongSubject => f.write_str("the wrap is for another key"),
            Self::StaleEpoch { epoch, min_epoch } => write!(f, "the wrap is from epoch {epoch}, before epoch {min_epoch}"),
            Self::WrongKey => f.write_str("the wrap was made to another public key"),
            Self::Open => f.write_str("the wrap did not open"),
        }
    }
}

impl std::error::Error for UnwrapError {}

struct Reader<'a> {
    bytes: &'a [u8],
}

impl Reader<'_> {
    fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        if self.bytes.len() < N {
            return Err(DecodeError::Truncated);
        }
        let (head, rest) = self.bytes.split_at(N);
        self.bytes = rest;
        let mut out = [0u8; N];
        out.copy_from_slice(head);
        Ok(out)
    }
}
