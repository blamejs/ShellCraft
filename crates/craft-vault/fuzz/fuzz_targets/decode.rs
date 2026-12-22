#![no_main]

use std::sync::LazyLock;

use craft_vault::{
    Checkpoint, CheckpointSignature, DeviceId, Enrollment, Entry, EntryDraft, Log, SignedHead, SigningKey, Tombstone, VaultId, VerifyingKey,
    WrapRecord, read_item_header,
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
        let enrollment = Enrollment { vault, first_device: first, first_key: key, device: first, key, head: checkpoint.position() };
        let _ = checkpoint.verify(&enrollment, &[]);
        let _ = checkpoint.verify_with_log(&Log::new(checkpoint.vault(), DeviceId([1; 16]), key), &[]);
    }
});
