//! Every decoder in the crate, run on damaged copies of a valid record. A decoder may refuse a
//! copy; it must not panic or hang, and a log fed what decodes must stay consistent.

use craft_testkit::hostile::{HammerConfig, hammer};
use craft_vault::{
    Access, Basis, Checkpoint, CheckpointSignature, Class, DeviceId, Enrollment, Entry, EntryDraft, EntryHash, Holder, ItemContext, ItemId, ItemKey,
    ItemVersions, KeyEntryList, Log, MAX_BASIS, MAX_GRACE_MS, Opener, Scope, SignedHead, Tombstone, VersionId, WrapRecord, Writer, open_item,
    read_item_header, seal_wrapped, wrap_set_hash, wrap_to_scope,
};

use crate::support::{Device, TestRng, VAULT, append, item, new_log, sign_next};

#[test]
fn sealed_items_and_wrap_records_survive_hostile_input() {
    let a = Device::new(1);
    let (mut log, mut entries) = new_log(&a);
    let scope = Scope::ThisDevice(a.id);
    let key = ItemKey::generate(&mut TestRng::new(1));
    let context = ItemContext { vault: VAULT, item: ItemId([4; 16]), writer: a.id, counter: 1, basis: Basis::default() };
    let body = seal_wrapped(&mut TestRng::new(2), &context, Class::Secret(Access::Unattended), 0, &scope, &key, b"sealed content").unwrap();
    let writer = Writer { log: &log, device: a.id, signing_key: &a.key, epoch: 0 };
    let wraps = wrap_to_scope(&mut TestRng::new(3), &writer, context.item, 0, &scope, &key).unwrap();
    let entry = sign_next(&log, &a, &EntryDraft::item(context.item, 1, wrap_set_hash(&wraps), body.clone(), 0).unwrap());
    append(&mut log, &mut entries, entry.clone());

    hammer(&HammerConfig::new("craft-vault sealed item", 2_000), &body, |bytes| {
        let _ = read_item_header(bytes);
    });
    let seed = wraps[0].to_bytes();
    hammer(&HammerConfig::new("craft-vault wrap record", 500), &seed, move |bytes| {
        if let Ok(record) = WrapRecord::from_bytes(bytes) {
            assert_eq!(WrapRecord::from_bytes(&record.to_bytes()).as_ref(), Ok(&record));
            let opener = Opener { log: &log, holder: Holder::Device(a.id, &a.wrap), vault_key: None, min_epoch: 0 };
            // Only the record the entry committed to opens it.
            if let Ok(opened) = open_item(&opener, &entry, std::slice::from_ref(&record)) {
                assert_eq!(record, wraps[0]);
                assert_eq!(&opened.plaintext[..], b"sealed content");
            }
        }
    });
}

#[test]
fn entries_survive_hostile_input() {
    let a = Device::new(1);
    let (log, _) = new_log(&a);
    let seed = sign_next(&log, &a, &item(1, b"sealed body")).to_bytes();
    assert!(log.clone().accept(&Entry::from_bytes(&seed).unwrap()).is_ok());
    hammer(&HammerConfig::new("craft-vault entry", 2_000), &seed, move |bytes| {
        if let Ok(entry) = Entry::from_bytes(bytes) {
            assert_eq!(Entry::from_bytes(&entry.to_bytes()).as_ref(), Ok(&entry));
            let mut fed = log.clone();
            if fed.accept(&entry).is_err() {
                assert_eq!(fed.head(), log.head());
            }
        }
    });
}

#[test]
fn device_adds_survive_hostile_input() {
    let a = Device::new(1);
    let b = Device::new(2);
    let (log, _) = new_log(&a);
    let seed = sign_next(&log, &a, &b.add(0)).to_bytes();
    hammer(&HammerConfig::new("craft-vault device add", 2_000), &seed, move |bytes| {
        if let Ok(entry) = Entry::from_bytes(bytes) {
            let mut fed = log.clone();
            let devices = fed.devices().count();
            if fed.accept(&entry).is_err() {
                assert_eq!(fed.devices().count(), devices);
                assert_eq!(fed.len(), log.len());
            }
        }
    });
}

#[test]
fn drafts_survive_hostile_input() {
    let seed = item(1, b"sealed body").to_bytes();
    hammer(&HammerConfig::new("craft-vault draft", 2_000), &seed, |bytes| {
        if let Ok(draft) = EntryDraft::from_bytes(bytes) {
            assert_eq!(EntryDraft::from_bytes(&draft.to_bytes()).as_ref(), Ok(&draft));
        }
    });
}

#[test]
fn item_headers_with_a_basis_survive_hostile_input() {
    let versions = (1..=3u8).map(|n| VersionId { device: DeviceId([n; 16]), counter: u64::from(n) });
    let context = ItemContext { vault: VAULT, item: ItemId([4; 16]), writer: DeviceId([4; 16]), counter: 4, basis: Basis::new(versions).unwrap() };
    let key = ItemKey::generate(&mut TestRng::new(1));
    let seed = seal_wrapped(&mut TestRng::new(2), &context, Class::Secret(Access::Presence), 0, &Scope::AllDevices, &key, b"content").unwrap();
    hammer(&HammerConfig::new("craft-vault item header basis", 2_000), &seed, |bytes| {
        if let Ok(header) = read_item_header(bytes) {
            assert!(header.basis.versions().count() <= MAX_BASIS);
        }
    });
}

#[test]
fn secret_access_rules_survive_hostile_input() {
    let context = ItemContext { vault: VAULT, item: ItemId([4; 16]), writer: DeviceId([1; 16]), counter: 1, basis: Basis::default() };
    let key = ItemKey::generate(&mut TestRng::new(1));
    let seed = seal_wrapped(&mut TestRng::new(2), &context, Class::Secret(Access::Grace(60_000)), 0, &Scope::AllDevices, &key, b"content").unwrap();
    hammer(&HammerConfig::new("craft-vault secret access", 2_000), &seed, |bytes| {
        if let Ok(header) = read_item_header(bytes) {
            // Only grace periods a writer can seal are read.
            if let Class::Secret(Access::Grace(ms)) = header.class {
                assert!((1..=MAX_GRACE_MS).contains(&ms));
            }
        }
    });
}

#[test]
fn checkpoints_signatures_and_tombstones_survive_hostile_input() {
    let a = Device::new(1);
    let b = Device::new(2);
    let (mut log, mut entries) = new_log(&a);
    let add = sign_next(&log, &a, &b.add(0));
    append(&mut log, &mut entries, add);
    let item_id = ItemId([4; 16]);
    let key = ItemKey::generate(&mut TestRng::new(1));
    let context = ItemContext { vault: VAULT, item: item_id, writer: b.id, counter: 1, basis: Basis::default() };
    let body = seal_wrapped(&mut TestRng::new(2), &context, Class::Settings, 0, &Scope::AllDevices, &key, b"x").unwrap();
    let version = sign_next(&log, &b, &EntryDraft::item(item_id, 1, EntryHash([3; 32]), body, 0).unwrap());
    append(&mut log, &mut entries, version.clone());
    let delete = sign_next(&log, &a, &EntryDraft::delete(item_id, 3, 0));
    append(&mut log, &mut entries, delete.clone());
    let mut tracker = ItemVersions::new(item_id);
    tracker.apply(&log, &version).unwrap();
    tracker.apply(&log, &delete).unwrap();
    let checkpoint = Checkpoint::build(&log, [&tracker]).unwrap();
    let signatures = [checkpoint.sign(a.id, &a.key), checkpoint.sign(b.id, &b.key)];
    let first_key = a.key.verifying_key();
    let (key, head, key_entries) = (b.key.verifying_key(), checkpoint.position(), KeyEntryList::of(&log));
    let enrollment = Enrollment { vault: VAULT, first_device: a.id, first_key, device: b.id, key, head, key_entries };

    let signed = checkpoint.clone();
    let full = log.clone();
    hammer(&HammerConfig::new("craft-vault checkpoint", 2_000), &checkpoint.to_bytes(), move |bytes| {
        if let Ok(read) = Checkpoint::from_bytes(bytes) {
            assert_eq!(Checkpoint::from_bytes(&read.to_bytes()).as_ref(), Ok(&read));
            // Only the checkpoint the two devices signed verifies with their signatures, for a
            // new device and for one that holds the log.
            if read.verify(&enrollment, &signatures).is_ok() {
                assert_eq!(read, signed);
            }
            if read.verify_with_log(&full, &signatures).is_ok() {
                assert_eq!(read, signed);
            }
        }
    });
    hammer(&HammerConfig::new("craft-vault checkpoint signature", 500), &signatures[0].to_bytes(), |bytes| {
        if let Ok(read) = CheckpointSignature::from_bytes(bytes) {
            assert_eq!(CheckpointSignature::from_bytes(&read.to_bytes()), Ok(read));
        }
    });
    let mut behind = Log::new(VAULT, a.id, first_key);
    for e in &entries[..2] {
        behind.accept(e).unwrap();
    }
    let verified = checkpoint.verify_with_log(&behind, &signatures).unwrap();
    hammer(&HammerConfig::new("craft-vault tombstone", 2_000), &version.tombstone().to_bytes(), move |bytes| {
        if let Ok(read) = Tombstone::from_bytes(bytes) {
            assert_eq!(Tombstone::from_bytes(&read.to_bytes()), Ok(read));
            let mut fed = behind.clone();
            // Only the removed version's own header and signature are taken in its place.
            if fed.accept_tombstone(&read, &verified).is_ok() {
                assert_eq!(read.hash(), version.hash());
            } else {
                assert_eq!(fed.len(), behind.len());
            }
        }
    });
}

#[test]
fn heads_survive_hostile_input() {
    let a = Device::new(1);
    let (log, _) = new_log(&a);
    let seed = SignedHead::sign(VAULT, a.id, log.head().unwrap(), 5, &a.key).to_bytes();
    hammer(&HammerConfig::new("craft-vault head", 2_000), &seed, |bytes| {
        if let Ok(head) = SignedHead::from_bytes(bytes) {
            assert_eq!(SignedHead::from_bytes(&head.to_bytes()), Ok(head));
        }
    });
}
