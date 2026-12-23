//! Damaged entries and request lines: the entry reader and the front Worker's checks fail cleanly.

use craft_testkit::hostile::{HammerConfig, hammer};
use craft_vault_relay::{EntryFormat, VaultId};
use shellcraft_vault_worker::entry::VaultEntries;
use shellcraft_vault_worker::front::admit;

use crate::support::{Device, EMPTY};

#[test]
fn damaged_entries_fail_cleanly() {
    let (device, added) = (Device::new(1), Device::new(2));
    let vault = VaultId::from_bytes([0x5e; 16]);
    for entry in [device.enroll(vault, EMPTY, &added), device.item(vault, EMPTY, b"sealed item")] {
        let key = device.key.verifying_key();
        hammer(&HammerConfig::new("vault entry", 5_000), &entry, move |bytes| {
            if let Some(view) = VaultEntries.read(bytes) {
                assert!(bytes.len() >= 240);
                assert_eq!(view.vault.as_bytes(), &bytes[4..20]);
            }
            let _ = VaultEntries.signed_by(bytes, &key);
        });
    }
}

#[test]
fn damaged_request_lines_fail_cleanly() {
    let path = "/v1/vaults/0123456789abcdef0123456789abcdef/entries/12";
    hammer(&HammerConfig::new("request path", 5_000), path.as_bytes(), |bytes| {
        let Ok(text) = std::str::from_utf8(bytes) else { return };
        if let Ok(route) = admit("GET", text, false, None) {
            assert_eq!(route.path(), text);
        }
    });
}
