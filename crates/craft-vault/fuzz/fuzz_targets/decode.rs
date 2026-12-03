#![no_main]

use craft_vault::{DeviceId, Entry, EntryDraft, Log, SignedHead, SigningKey, VaultId, WrapRecord, read_item_header, split_frame};
use libfuzzer_sys::fuzz_target;

// Every decoder, and a log fed whatever decodes as an entry.
fuzz_target!(|bytes: &[u8]| {
    let _ = EntryDraft::from_bytes(bytes);
    let _ = SignedHead::from_bytes(bytes);
    let _ = read_item_header(bytes);
    let _ = WrapRecord::from_bytes(bytes);
    let _ = split_frame(bytes);
    if let Ok(entry) = Entry::from_bytes(bytes) {
        let key = SigningKey::from_bytes(&[1; 32]).verifying_key();
        let mut log = Log::new(VaultId([0; 16]), DeviceId([1; 16]), key);
        let _ = log.accept(&entry);
    }
});
