#![no_main]

use craft_vault::{
    Checkpoint, CheckpointSignature, DeviceId, Entry, EntryDraft, Log, SignedHead, SigningKey, Tombstone, VaultId, WrapRecord, read_item_header,
};
use libfuzzer_sys::fuzz_target;

// Every decoder, a log fed whatever decodes as an entry, and a checkpoint checked against the
// first device whatever decodes as one.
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
        let _ = checkpoint.verify(DeviceId([1; 16]), &key, &[]);
    }
});
