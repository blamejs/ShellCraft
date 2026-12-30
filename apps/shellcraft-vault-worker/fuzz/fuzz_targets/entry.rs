#![no_main]

use std::sync::OnceLock;

use craft_vault::{DeviceId, Entry, EntryDraft, EntryHash, ItemId, MAX_BODY, SigningKey, VaultId, WrapSecretKey};
use craft_vault_relay::{EntryFormat, EntryView};
use libfuzzer_sys::fuzz_target;
use shellcraft_vault_worker::entry::VaultEntries;

fn field<const N: usize>(input: &[u8], start: usize) -> [u8; N] {
    let mut output = [0; N];
    for (byte, source) in output.iter_mut().zip(input.iter().skip(start)) {
        *byte = *source;
    }
    output
}

fn assert_same_entry(view: EntryView, entry: &Entry) {
    let header = entry.header();
    assert_eq!(view.vault.as_bytes(), &header.vault.0);
    assert_eq!(view.device.as_bytes(), &header.device.0);
    assert_eq!(view.position, header.sequence);
    assert_eq!(view.previous, header.previous.0);
    assert_eq!(view.hash, entry.hash().0);
    assert_eq!(view.added.map(|(device, key)| (*device.as_bytes(), key)), entry.added_device().map(|(device, key)| (device.0, key)));
}

fuzz_target!(|bytes: &[u8]| {
    if let Some(view) = VaultEntries.read(bytes) {
        let entry = Entry::from_bytes(bytes).expect("the client can read an entry accepted by the Worker");
        assert_same_entry(view, &entry);
    }

    // Generate whole entries too so malformed random framing is not the only input tested.
    static WRAP_KEY: OnceLock<WrapSecretKey> = OnceLock::new();
    let wrap_key = WRAP_KEY.get_or_init(|| WrapSecretKey::from_seed(&[1; 32])).public_key();
    let mode = bytes.first().copied().unwrap_or(0);
    let vault = VaultId(field(bytes, 1));
    let device = DeviceId(field(bytes, 17));
    let previous = EntryHash(field(bytes, 33));
    let position = u64::from_be_bytes(field(bytes, 65));
    let key = SigningKey::from_bytes(&field(bytes, 73));
    let (draft, position, accepted) = match mode % 4 {
        0 => {
            let body = bytes.get(201..).unwrap_or_default();
            let body = if mode & 0xf8 == 0xf8 {
                let pattern = if body.is_empty() { &[0] } else { body };
                pattern.iter().copied().cycle().take(MAX_BODY).collect()
            } else {
                body[..body.len().min(MAX_BODY)].to_vec()
            };
            let counter = u64::from_be_bytes(field(bytes, 153)).max(1);
            let time_ms = u64::from_be_bytes(field(bytes, 161));
            let wrap_set = if mode & 4 == 0 {
                EntryHash::ZERO
            } else {
                match EntryHash(field(bytes, 169)) {
                    EntryHash::ZERO => EntryHash([1; 32]),
                    hash => hash,
                }
            };
            let draft = EntryDraft::item(ItemId(field(bytes, 105)), counter, wrap_set, body, time_ms).expect("bounded client item body");
            (draft, position, true)
        }
        1 => {
            let enrolled = SigningKey::from_bytes(&field(bytes, 105));
            let draft = EntryDraft::device_add(DeviceId(field(bytes, 137)), &enrolled.verifying_key(), wrap_key, 0);
            (draft, position, true)
        }
        2 => (EntryDraft::recovery_key(wrap_key, 0), 1, true),
        _ => (EntryDraft::recovery_key(wrap_key, 0), position.max(2), false),
    };
    let entry = Entry::sign(vault, position, previous, device, &key, &draft);
    let view = VaultEntries.read(&entry.to_bytes());
    if accepted {
        assert_same_entry(view.expect("the Worker accepts a client-written entry"), &entry);
    } else {
        assert!(view.is_none(), "a recovery entry must follow the initial device");
    }
});
