//! Devices, logs and drafts shared by the tests.

use std::convert::Infallible;

use craft_vault::{Accepted, DeviceId, Entry, EntryDraft, EntryHash, ItemId, Log, SIGNATURE_LEN, SigningKey, VaultId, VerifyingKey, WrapSecretKey};
use rand_core::{TryCryptoRng, TryRng};

/// A device of a test vault: its id, its signing key and its wrapping key pair.
pub struct Device {
    pub id: DeviceId,
    pub key: SigningKey,
    pub wrap: WrapSecretKey,
}

impl Device {
    pub fn new(n: u8) -> Self {
        Self { id: DeviceId([n; 16]), key: SigningKey::from_bytes(&[n; 32]), wrap: WrapSecretKey::from_seed(&[n; 32]) }
    }

    /// The draft of a device-add entry that adds this device with its keys.
    pub fn add(&self, time_ms: u64) -> EntryDraft {
        EntryDraft::device_add(self.id, &self.key.verifying_key(), self.wrap.public_key(), time_ms)
    }
}

pub const VAULT: VaultId = VaultId([0xA5; 16]);

/// A log whose first device is `first`, holding the entry that adds it.
pub fn new_log(first: &Device) -> (Log, Vec<Entry>) {
    let mut log = Log::new(VAULT, first.id, first.key.verifying_key());
    let genesis = sign_next(&log, first, &first.add(0));
    log.accept(&genesis).unwrap();
    (log, vec![genesis])
}

/// `draft` signed by `device` as the entry after `log`'s head.
pub fn sign_next(log: &Log, device: &Device, draft: &EntryDraft) -> Entry {
    let (sequence, previous) = log.head().map_or((0, EntryHash::ZERO), |h| (h.sequence + 1, h.hash));
    Entry::sign(log.vault(), sequence, previous, device.id, &device.key, draft)
}

/// The identity point as a key, and a signature by it that satisfies the plain verification
/// equation for every message: `R` is the base point and `s` is 1.
pub fn small_order_key_and_signature() -> (VerifyingKey, [u8; SIGNATURE_LEN]) {
    let mut identity = [0; 32];
    identity[0] = 1;
    let mut signature = [0; SIGNATURE_LEN];
    signature[..32].fill(0x66);
    signature[0] = 0x58;
    signature[32] = 1;
    (VerifyingKey::from_bytes(&identity).unwrap(), signature)
}

/// Appends `entry` to `log` and records it in `entries`. An entry the log already holds fails.
pub fn append(log: &mut Log, entries: &mut Vec<Entry>, entry: Entry) {
    assert_eq!(log.accept(&entry), Ok(Accepted::Appended));
    entries.push(entry);
}

/// A draft of an item version with `body`.
pub fn item(n: u8, body: &[u8]) -> EntryDraft {
    EntryDraft::item(ItemId([n; 16]), 1, EntryHash([n; 32]), body.to_vec(), u64::from(n)).unwrap()
}

/// A deterministic generator for tests: BLAKE3's output stream from a seed.
pub struct TestRng(blake3::OutputReader);

impl TestRng {
    pub fn new(seed: u8) -> Self {
        Self(blake3::Hasher::new_derive_key("craft-vault tests").update(&[seed]).finalize_xof())
    }
}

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
