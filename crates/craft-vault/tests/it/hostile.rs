//! Every decoder in the crate, run on damaged copies of a valid record. A decoder may refuse a
//! copy; it must not panic or hang, and a log fed what decodes must stay consistent.

use craft_testkit::hostile::{HammerConfig, hammer};
use craft_vault::{
    Basis, Class, DeviceId, Entry, EntryDraft, Holder, ItemContext, ItemId, ItemKey, Log, MAX_BASIS, Opener, Scope, SignedHead, VersionId,
    WrapRecord, Writer, open_item, read_item_header, seal_wrapped, wrap_set_hash, wrap_to_scope,
};

use crate::support::{Device, TestRng, VAULT, append, item, new_log, sign_next};

#[test]
fn sealed_items_and_wrap_records_survive_hostile_input() {
    let a = Device::new(1);
    let (mut log, mut entries) = new_log(&a);
    let scope = Scope::ThisDevice(a.id);
    let key = ItemKey::generate(&mut TestRng::new(1));
    let context = ItemContext { vault: VAULT, item: ItemId([4; 16]), counter: 1, basis: Basis::default() };
    let body = seal_wrapped(&mut TestRng::new(2), &context, Class::Secret, 0, &scope, &key, b"sealed content").unwrap();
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
    let first_key = a.key.verifying_key();
    let first_device = a.id;
    hammer(&HammerConfig::new("craft-vault entry", 2_000), &seed, move |bytes| {
        if let Ok(entry) = Entry::from_bytes(bytes) {
            assert_eq!(Entry::from_bytes(&entry.to_bytes()).as_ref(), Ok(&entry));
            let mut log = Log::new(VAULT, first_device, first_key);
            let before = log.len();
            if log.accept(&entry).is_err() {
                assert_eq!(log.len(), before);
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
    let context = ItemContext { vault: VAULT, item: ItemId([4; 16]), counter: 4, basis: Basis::new(versions).unwrap() };
    let key = ItemKey::generate(&mut TestRng::new(1));
    let seed = seal_wrapped(&mut TestRng::new(2), &context, Class::Secret, 0, &Scope::AllDevices, &key, b"content").unwrap();
    hammer(&HammerConfig::new("craft-vault item header basis", 2_000), &seed, |bytes| {
        if let Ok(header) = read_item_header(bytes) {
            assert!(header.basis.versions().count() <= MAX_BASIS);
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
