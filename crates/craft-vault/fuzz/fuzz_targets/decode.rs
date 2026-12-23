#![no_main]

use std::sync::LazyLock;

use craft_vault::{
    Checkpoint, CheckpointSignature, DeviceId, Enrollment, Entry, EntryDraft, EntryHash, KeyEntryList, Log, MAX_DEVICES, Position, SignedHead,
    SigningKey, Tombstone, VaultId, VerifyingKey, WrapRecord, read_item_header,
};
use libfuzzer_sys::fuzz_target;

/// The first device's key, derived once.
static FIRST_KEY: LazyLock<VerifyingKey> = LazyLock::new(|| SigningKey::from_bytes(&[1; 32]).verifying_key());

// Every decoder, a log fed whatever decodes as an entry, and a checkpoint checked against the
// first device, for a new device and for one that holds an empty log, whatever decodes as one.
fuzz_target!(|bytes: &[u8]| {
    let _ = EntryDraft::from_bytes(bytes);
    let _ = SignedHead::from_bytes(bytes);
    let _ = read_item_header(bytes);
    let _ = WrapRecord::from_bytes(bytes);
    let _ = Tombstone::from_bytes(bytes);
    let _ = CheckpointSignature::from_bytes(bytes);
    let key = *FIRST_KEY;
    if let Ok(entry) = Entry::from_bytes(bytes) {
        let mut log = Log::new(VaultId([0; 16]), DeviceId([1; 16]), key);
        let _ = log.accept(&entry);
    }
    if let Ok(checkpoint) = Checkpoint::from_bytes(bytes) {
        let (vault, first) = (checkpoint.vault(), DeviceId([1; 16]));
        // Positions read from the end of the bytes, an 8-byte sequence and a 32-byte hash each.
        let positions = bytes.rchunks_exact(8 + 32).map(|p| {
            let mut hash = [0; 32];
            hash.copy_from_slice(&p[8..]);
            Position { sequence: p[..8].iter().fold(0, |n, &b| n << 8 | u64::from(b)), hash: EntryHash(hash) }
        });
        // A refused list leaves an empty one, so that the checkpoint is checked all the same.
        if let Ok(key_entries) = KeyEntryList::new(positions).or_else(|_| KeyEntryList::new([])) {
            assert!(key_entries.positions().count() <= MAX_DEVICES + 1);
            let enrollment = Enrollment { vault, first_device: first, first_key: key, device: first, key, head: checkpoint.position(), key_entries };
            let _ = checkpoint.verify(&enrollment, &[]);
        }
        let _ = checkpoint.verify_with_log(&Log::new(checkpoint.vault(), DeviceId([1; 16]), key), &[]);
    }
});
