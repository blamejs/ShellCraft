#![no_main]

use craft_vault::{
    Checkpoint, CheckpointSignature, DeviceId, Enrollment, Entry, EntryDraft, Log, SignedHead, SigningKey, Tombstone, VaultId, WrapRecord,
    read_item_header,
};
use libfuzzer_sys::fuzz_target;

// Every decoder, a log fed whatever decodes as an entry, and a checkpoint checked against the
// first device, for a new device and for one that holds an empty log, whatever decodes as one.
fuzz_target!(|bytes: &[u8]| {
    let _ = EntryDraft::from_bytes(bytes);
    let _ = SignedHead::from_bytes(bytes);
    let _ = read_item_header(bytes);
    let _ = WrapRecord::from_bytes(bytes);
    let _ = Tombstone::from_bytes(bytes);
    let _ = CheckpointSignature::from_bytes(bytes);
    let key = SigningKey::from_bytes(&[1; 32]).verifying_key();
    if let Ok(entry) = Entry::from_bytes(bytes) {
        let mut log = Log::new(VaultId([0; 16]), DeviceId([1; 16]), key);
        let _ = log.accept(&entry);
    }
    if let Ok(checkpoint) = Checkpoint::from_bytes(bytes) {
        let enrollment = Enrollment { first_device: DeviceId([1; 16]), first_key: key, device: DeviceId([1; 16]), key, head: checkpoint.position() };
        let _ = checkpoint.verify(&enrollment, &[]);
        let _ = checkpoint.verify_with_log(&Log::new(checkpoint.vault(), DeviceId([1; 16]), key), &[]);
    }
});
