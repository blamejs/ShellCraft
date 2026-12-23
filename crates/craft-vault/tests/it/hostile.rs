//! Every decoder in the crate, run on damaged copies of a valid record. A decoder may refuse a
//! copy; it must not panic or hang, and a log fed what decodes must stay consistent.

use craft_testkit::hostile::{HammerConfig, hammer};
use craft_vault::{Entry, EntryDraft, Log, SignedHead};

use crate::support::{Device, VAULT, item, new_log, sign_next};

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
    let seed = sign_next(&log, &a, &EntryDraft::device_add(b.id, &b.key.verifying_key(), 0)).to_bytes();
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
