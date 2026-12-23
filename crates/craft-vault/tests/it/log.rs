use craft_vault::{
    Accepted, Comparison, DEVICE_ADD_BODY_LEN, DRAFT_HEADER_LEN, DeviceId, Entry, EntryDraft, EntryHash, HEADER_LEN, Log, LogError, MAX_DEVICES,
    Position, SIGNATURE_LEN, SigningKey, VaultId, VerifyingKey, WrapSecretKey,
};
use ed25519_dalek::{Signature, Verifier as _};

use crate::support::{Device, VAULT, append, item, new_log, sign_next, small_order_key_and_signature};

#[test]
fn a_second_device_reads_the_whole_log_and_ends_at_the_same_head() {
    let a = Device::new(1);
    let b = Device::new(2);
    let (mut log, mut entries) = new_log(&a);
    let add = sign_next(&log, &a, &b.add(1));
    append(&mut log, &mut entries, add);
    let by_b = sign_next(&log, &b, &item(3, b"from b"));
    append(&mut log, &mut entries, by_b);

    let mut other = Log::new(VAULT, a.id, a.key.verifying_key());
    for entry in &entries {
        let bytes = entry.to_bytes();
        assert_eq!(other.accept(&Entry::from_bytes(&bytes).unwrap()), Ok(Accepted::Appended));
    }
    assert_eq!(other.head(), log.head());
    assert_eq!(other.compare(log.head()), Comparison::Same);
}

#[test]
fn an_entry_sent_twice_is_held_once() {
    let a = Device::new(1);
    let (mut log, entries) = new_log(&a);
    let len = log.len();
    assert_eq!(log.accept(&entries[0]), Ok(Accepted::AlreadyHeld));
    assert_eq!(log.len(), len);
}

#[test]
fn a_different_entry_at_a_held_sequence_is_a_fork() {
    let a = Device::new(1);
    let (mut log, _) = new_log(&a);
    let before = log.head();
    let first = sign_next(&log, &a, &item(1, b"one"));
    log.accept(&first).unwrap();
    // Another history from the same head: same sequence, different content.
    let rival = Entry::sign(VAULT, 1, before.unwrap().hash, a.id, &a.key, &item(1, b"two"));
    assert_eq!(log.accept(&rival), Err(LogError::Fork { sequence: 1 }));
}

#[test]
fn an_entry_that_names_another_previous_hash_is_a_fork() {
    let a = Device::new(1);
    let (mut log, _) = new_log(&a);
    let entry = Entry::sign(VAULT, 1, EntryHash([1; 32]), a.id, &a.key, &item(1, b"x"));
    assert_eq!(log.accept(&entry), Err(LogError::Fork { sequence: 1 }));
    assert_eq!(log.len(), 1);
}

#[test]
fn an_entry_past_the_next_sequence_is_a_gap() {
    let a = Device::new(1);
    let (mut log, _) = new_log(&a);
    let entry = Entry::sign(VAULT, 5, log.head().unwrap().hash, a.id, &a.key, &item(1, b"x"));
    assert_eq!(log.accept(&entry), Err(LogError::Gap { expected: 1, found: 5 }));
}

#[test]
fn an_entry_of_another_vault_is_refused() {
    let a = Device::new(1);
    let (mut log, _) = new_log(&a);
    let head = log.head().unwrap();
    let entry = Entry::sign(VaultId([1; 16]), 1, head.hash, a.id, &a.key, &item(1, b"x"));
    assert_eq!(log.accept(&entry), Err(LogError::WrongVault));
}

#[test]
fn the_first_entry_must_add_the_first_device_with_its_key() {
    let a = Device::new(1);
    let intruder = Device::new(9);
    let mut log = Log::new(VAULT, a.id, a.key.verifying_key());
    // Signed by another device.
    let by_intruder = Entry::sign(VAULT, 0, EntryHash::ZERO, intruder.id, &intruder.key, &intruder.add(0));
    assert_eq!(log.accept(&by_intruder), Err(LogError::BadFirstEntry));
    // The first device, adding another key for itself.
    let other_key =
        Entry::sign(VAULT, 0, EntryHash::ZERO, a.id, &a.key, &EntryDraft::device_add(a.id, &intruder.key.verifying_key(), a.wrap.public_key(), 0));
    assert_eq!(log.accept(&other_key), Err(LogError::BadFirstEntry));
    // An item first.
    let item_first = Entry::sign(VAULT, 0, EntryHash::ZERO, a.id, &a.key, &item(1, b"x"));
    assert_eq!(log.accept(&item_first), Err(LogError::BadFirstEntry));
    // Claimed by the first device but signed with another key.
    let forged = Entry::sign(VAULT, 0, EntryHash::ZERO, a.id, &intruder.key, &a.add(0));
    assert_eq!(log.accept(&forged), Err(LogError::BadSignature));
    assert!(log.is_empty());
}

#[test]
fn a_device_that_no_verified_entry_added_cannot_sign() {
    let a = Device::new(1);
    let stranger = Device::new(7);
    let (mut log, _) = new_log(&a);
    let entry = sign_next(&log, &stranger, &item(1, b"x"));
    assert_eq!(log.accept(&entry), Err(LogError::UnknownDevice(stranger.id)));
    // A device can not add itself either: the add must be signed by a device already in the vault.
    let self_add = sign_next(&log, &stranger, &stranger.add(0));
    assert_eq!(log.accept(&self_add), Err(LogError::UnknownDevice(stranger.id)));
    assert!(log.device_key(stranger.id).is_none());
}

#[test]
fn an_entry_claiming_a_known_device_but_signed_with_another_key_is_refused() {
    let a = Device::new(1);
    let (mut log, _) = new_log(&a);
    let forged = Device { id: a.id, key: SigningKey::from_bytes(&[8; 32]), wrap: WrapSecretKey::from_seed(&[8; 32]) };
    let entry = sign_next(&log, &forged, &item(1, b"x"));
    assert_eq!(log.accept(&entry), Err(LogError::BadSignature));
}

#[test]
fn an_entry_signed_with_a_small_order_key_is_refused() {
    let a = Device::new(1);
    let (weak, signature) = small_order_key_and_signature();
    let mut log = Log::new(VAULT, a.id, weak);
    let mut bytes = sign_next(&log, &a, &EntryDraft::device_add(a.id, &weak, a.wrap.public_key(), 0)).to_bytes();
    bytes[HEADER_LEN..HEADER_LEN + SIGNATURE_LEN].copy_from_slice(&signature);
    let message = [b"craft-vault entry signature v1\0", &bytes[..HEADER_LEN]].concat();
    assert!(weak.verify(&message, &Signature::from_bytes(&signature)).is_ok(), "the plain check accepts it");
    let entry = Entry::from_bytes(&bytes).unwrap();
    assert!(!entry.signed_by(&weak));
    assert_eq!(log.accept(&entry), Err(LogError::BadSignature));
    assert!(log.is_empty());
}

#[test]
fn a_device_add_must_name_a_new_device_and_a_new_usable_key() {
    let a = Device::new(1);
    let b = Device::new(2);
    let (mut log, _) = new_log(&a);
    let again = sign_next(&log, &a, &EntryDraft::device_add(a.id, &b.key.verifying_key(), b.wrap.public_key(), 0));
    assert_eq!(log.accept(&again), Err(LogError::DeviceAlreadyAdded(a.id)));
    let same_key = sign_next(&log, &a, &EntryDraft::device_add(b.id, &a.key.verifying_key(), b.wrap.public_key(), 0));
    assert_eq!(log.accept(&same_key), Err(LogError::KeyAlreadyAdded));
    let same_wrap_key = sign_next(&log, &a, &EntryDraft::device_add(b.id, &b.key.verifying_key(), a.wrap.public_key(), 0));
    assert_eq!(log.accept(&same_wrap_key), Err(LogError::KeyAlreadyAdded));

    // The identity point, a key of small order, is refused.
    let mut weak = [0u8; 32];
    weak[0] = 1;
    let weak_add = sign_next(&log, &a, &device_add_with_raw_key(b.id, weak));
    assert_eq!(log.accept(&weak_add), Err(LogError::BadDeviceAdd));

    // A wrap key whose ML-KEM part is not a valid key is refused.
    let mut bytes = b.add(0).to_bytes();
    let wrap_at = DRAFT_HEADER_LEN + 16 + 32;
    bytes[wrap_at..wrap_at + 1152].fill(0xFF);
    let bad_wrap = sign_next(&log, &a, &EntryDraft::from_bytes(&bytes).unwrap());
    assert_eq!(log.accept(&bad_wrap), Err(LogError::BadDeviceAdd));
    assert!(log.device_key(b.id).is_none());
    assert!(log.device_wrap_key(b.id).is_none());
}

#[test]
fn a_device_add_with_a_key_outside_the_prime_order_subgroup_is_refused() {
    let a = Device::new(1);
    let b = Device::new(2);
    let (mut log, _) = new_log(&a);
    // The first device's key plus the point of order 2, (0, -1): another key, whose signatures the
    // first device can make for some messages.
    let mut order_two = [0xff; 32];
    order_two[0] = 0xec;
    order_two[31] = 0x7f;
    let order_two = VerifyingKey::from_bytes(&order_two).unwrap().to_edwards();
    let mixed = (a.key.verifying_key().to_edwards() + order_two).compress().to_bytes();
    assert!(!VerifyingKey::from_bytes(&mixed).unwrap().is_weak());
    // A point whose y coordinate is below 19 has a second encoding, y + 2^255 - 19.
    let second_encodings = (0..19u8).flat_map(|y| [0x7f, 0xff].map(|last| (y, last))).map(|(y, last)| {
        let mut bytes = [0xff; 32];
        bytes[0] = 0xed + y;
        bytes[31] = last;
        bytes
    });
    let mut decoded = 0;
    for key in second_encodings.chain([mixed]).filter(|key| VerifyingKey::from_bytes(key).is_ok()) {
        decoded += 1;
        let add = sign_next(&log, &a, &device_add_with_raw_key(b.id, key));
        assert_eq!(log.accept(&add), Err(LogError::BadDeviceAdd), "{key:02x?}");
    }
    assert!(decoded > 1, "no second encoding decoded");
    assert!(log.device_key(b.id).is_none());
}

#[test]
fn a_device_add_with_an_item_a_counter_a_wrap_set_or_a_body_of_another_length_is_refused() {
    let a = Device::new(1);
    let b = Device::new(2);
    let (mut log, _) = new_log(&a);
    let good = b.add(0).to_bytes();
    // The draft's byte form: version, kind, time, then item at 12..28, counter at 28..36, wrap
    // set at 36..68, body length at 68..72 and the body.
    for (name, at) in [("item", 12), ("counter", 35), ("wrap set", 36)] {
        let mut bytes = good.clone();
        bytes[at] = 1;
        let entry = sign_next(&log, &a, &EntryDraft::from_bytes(&bytes).unwrap());
        assert_eq!(log.accept(&entry), Err(LogError::BadDeviceAdd), "{name}");
    }
    for body_len in [DEVICE_ADD_BODY_LEN - 1, DEVICE_ADD_BODY_LEN + 1] {
        let mut bytes = good[..DRAFT_HEADER_LEN - 4].to_vec();
        bytes.extend_from_slice(&u32::try_from(body_len).unwrap().to_be_bytes());
        bytes.extend((0..body_len).map(|i| good[DRAFT_HEADER_LEN + i % DEVICE_ADD_BODY_LEN]));
        let entry = sign_next(&log, &a, &EntryDraft::from_bytes(&bytes).unwrap());
        assert_eq!(log.accept(&entry), Err(LogError::BadDeviceAdd), "body of {body_len} bytes");
    }
    assert!(log.device_key(b.id).is_none());
    assert_eq!(log.len(), 1);
}

fn device_add_with_raw_key(device: DeviceId, key: [u8; 32]) -> EntryDraft {
    let d = Device::new(99);
    let mut bytes = EntryDraft::device_add(device, &d.key.verifying_key(), d.wrap.public_key(), 0).to_bytes();
    let key_at = DRAFT_HEADER_LEN + 16;
    bytes[key_at..key_at + 32].copy_from_slice(&key);
    EntryDraft::from_bytes(&bytes).unwrap()
}

#[test]
fn a_vault_holds_at_most_sixteen_devices() {
    let a = Device::new(1);
    let (mut log, mut entries) = new_log(&a);
    for n in 2..=u8::try_from(MAX_DEVICES).unwrap() {
        let d = Device::new(n);
        let add = sign_next(&log, &a, &d.add(0));
        append(&mut log, &mut entries, add);
    }
    assert_eq!(log.devices().count(), MAX_DEVICES);
    let extra = Device::new(200);
    let add = sign_next(&log, &a, &extra.add(0));
    assert_eq!(log.accept(&add), Err(LogError::TooManyDevices));
}

#[test]
fn compare_tells_a_rollback_from_a_fork_and_from_a_log_that_is_ahead() {
    let a = Device::new(1);
    let (mut log, mut entries) = new_log(&a);
    for n in 1..=3 {
        let e = sign_next(&log, &a, &item(n, b"x"));
        append(&mut log, &mut entries, e);
    }
    let head = log.head().unwrap();
    assert_eq!(log.compare(Some(head)), Comparison::Same);
    assert_eq!(log.compare(Some(Position { sequence: 1, hash: entries[1].hash() })), Comparison::Behind);
    assert_eq!(log.compare(None), Comparison::Behind);
    assert_eq!(log.compare(Some(Position { sequence: 1, hash: EntryHash([3; 32]) })), Comparison::Forked);
    assert_eq!(log.compare(Some(Position { sequence: head.sequence + 1, hash: EntryHash([3; 32]) })), Comparison::Ahead);
}
