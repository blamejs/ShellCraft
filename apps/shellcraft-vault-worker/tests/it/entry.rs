//! The relay's reader of vault entries reads the fields an append is checked against, and
//! refuses an entry the clients would not read the same way.

use craft_vault_relay::{EntryFormat, VaultId};
use shellcraft_vault_worker::entry::{KIND_DEVICE_ADD, KIND_ITEM, MAX_BODY, VaultEntries};

use crate::support::{Device, EMPTY, after, entry, hash};

const VAULT: VaultId = VaultId::from_bytes([0x5e; 16]);

#[test]
fn an_item_entry_reads_its_place_device_and_hash() {
    let device = Device::new(1);
    let first = device.enroll(VAULT, EMPTY, &device);
    let second = device.item(VAULT, after(EMPTY, &first), b"sealed item");
    let view = VaultEntries.read(&second).unwrap();
    assert_eq!((view.vault, view.position, view.previous, view.device), (VAULT, 1, hash(&first), device.id));
    assert_eq!(view.hash, hash(&second));
    assert_eq!(view.added, None);
    assert!(VaultEntries.signed_by(&second, &device.key.verifying_key()));
}

#[test]
fn a_device_add_reads_the_device_and_key_it_enrolls() {
    let (first, second) = (Device::new(1), Device::new(2));
    let view = VaultEntries.read(&first.enroll(VAULT, EMPTY, &second)).unwrap();
    assert_eq!(view.added, Some((second.id, second.key.verifying_key().to_bytes())));
}

#[test]
fn an_entry_whose_body_does_not_match_its_header_is_unreadable() {
    let device = Device::new(1);
    let mut changed = device.item(VAULT, EMPTY, b"sealed item");
    *changed.last_mut().unwrap() ^= 1;
    assert_eq!(VaultEntries.read(&changed), None, "a body that does not hash to the header's body hash");
    let mut longer = device.item(VAULT, EMPTY, b"sealed item");
    longer.push(0);
    assert_eq!(VaultEntries.read(&longer), None, "a body longer than the header says");
    let full = device.item(VAULT, EMPTY, b"sealed item");
    assert_eq!(VaultEntries.read(&full[..full.len() - 1]), None, "a body shorter than the header says");
    assert_eq!(VaultEntries.read(&full[..200]), None, "an entry cut inside its signature");
}

#[test]
fn an_entry_of_another_version_or_kind_is_unreadable() {
    let device = Device::new(1);
    let mut version = device.item(VAULT, EMPTY, b"x");
    version[1] = 2;
    assert_eq!(VaultEntries.read(&version), None);
    let kind = crate::support::entry(VAULT, EMPTY, device.id, &device.key, 3, b"x");
    assert_eq!(VaultEntries.read(&kind), None);
    assert!(VaultEntries.read(&crate::support::entry(VAULT, EMPTY, device.id, &device.key, KIND_ITEM, b"x")).is_some());
}

#[test]
fn a_device_add_whose_body_is_not_a_device_and_key_is_unreadable() {
    let device = Device::new(1);
    for len in [0, 47, 49] {
        let malformed = entry(VAULT, EMPTY, device.id, &device.key, KIND_DEVICE_ADD, &vec![7; len]);
        assert_eq!(VaultEntries.read(&malformed), None, "{len}-byte device-add body");
    }
}

#[test]
fn a_body_over_the_limit_is_unreadable() {
    let device = Device::new(1);
    assert!(VaultEntries.read(&device.item(VAULT, EMPTY, &vec![1; MAX_BODY])).is_some());
    assert_eq!(VaultEntries.read(&device.item(VAULT, EMPTY, &vec![1; MAX_BODY + 1])), None);
}

#[test]
fn the_signature_covers_the_header() {
    let (device, other) = (Device::new(1), Device::new(2));
    let item = device.item(VAULT, EMPTY, b"sealed item");
    assert!(!VaultEntries.signed_by(&item, &other.key.verifying_key()));
    let mut moved = item.clone();
    moved[27] ^= 1;
    assert!(!VaultEntries.signed_by(&moved, &device.key.verifying_key()), "a changed position");
    assert!(!VaultEntries.signed_by(&item[..230], &device.key.verifying_key()), "a cut signature");
}
