use std::collections::BTreeSet;

use craft_vault::{
    Accepted, Basis, BatchLimits, Class, DeviceId, EntryDraft, EntryHash, EntryKind, Holder, ItemContext, ItemError, ItemId, ItemKey, ItemVersions,
    Log, LogError, MAX_BODY, MAX_DEVICES, MergeError, Opener, Outbox, OutboxError, OutboxLimits, Recipient, Scope, StaleDraft, SubmissionProgress,
    VaultKey, WrapSecretKey, WrapStore, Writer, check_wraps, open_item, seal_under_vault_key, seal_wrapped, wrap_to_scope,
};

use crate::support::{Device, TestRng, VAULT, append, item, new_log, sign_next};

fn two_devices() -> (Device, Device, Log) {
    let a = Device::new(1);
    let b = Device::new(2);
    let (mut log, mut entries) = new_log(&a);
    let add = sign_next(&log, &a, &b.add(0));
    append(&mut log, &mut entries, add);
    (a, b, log)
}

fn no_wraps() -> WrapStore {
    WrapStore::new(VAULT)
}

#[test]
fn drafts_go_out_in_order_and_leave_once_acknowledged() {
    let (a, _, mut log) = two_devices();
    let mut outbox = Outbox::default();
    for n in 1..=3 {
        outbox.push(item(n, b"x")).unwrap();
    }
    let batch = outbox.batch(&log, &no_wraps(), a.id, &a.key, BatchLimits::default()).unwrap();
    assert_eq!(batch.len(), 3);
    let items: Vec<ItemId> = batch.iter().map(|e| e.header().item).collect();
    assert_eq!(items, [ItemId([1; 16]), ItemId([2; 16]), ItemId([3; 16])]);
    // The back end accepts the first two.
    for entry in &batch[..2] {
        assert_eq!(log.accept(entry), Ok(Accepted::Appended));
    }
    outbox.acknowledge(2).unwrap();
    assert_eq!(outbox.len(), 1);
    let rest = outbox.batch(&log, &no_wraps(), a.id, &a.key, BatchLimits::default()).unwrap();
    assert_eq!(rest, batch[2..]);
    log.accept(&rest[0]).unwrap();
    outbox.acknowledge(1).unwrap();
    assert!(outbox.is_empty());
    assert_eq!(outbox.bytes(), 0);
}

#[test]
fn a_batch_refused_because_another_device_wrote_first_is_signed_again_after_the_new_head() {
    let (a, b, mut log) = two_devices();
    let mut a_log = log.clone();
    let mut outbox = Outbox::default();
    outbox.push(item(1, b"offline write")).unwrap();
    let stale = outbox.batch(&a_log, &no_wraps(), a.id, &a.key, BatchLimits::default()).unwrap();

    // b appends first; the back end's log moves on.
    let by_b = sign_next(&log, &b, &item(2, b"b wrote first"));
    log.accept(&by_b).unwrap();
    assert!(matches!(log.accept(&stale[0]), Err(LogError::Fork { .. })));

    // a fetches b's entry, then signs its outbox again.
    a_log.accept(&by_b).unwrap();
    let fresh = outbox.batch(&a_log, &no_wraps(), a.id, &a.key, BatchLimits::default()).unwrap();
    assert_eq!(fresh[0].header().previous, by_b.hash());
    assert_eq!(fresh[0].body(), stale[0].body());
    assert_eq!(log.accept(&fresh[0]), Ok(Accepted::Appended));
}

#[test]
fn a_partial_submission_retires_only_its_proven_prefix() {
    let (a, b, mut log) = two_devices();
    let mut outbox = Outbox::default();
    let drafts = [item(1, b"first"), item(2, b"second"), item(3, b"third")];
    for draft in &drafts {
        outbox.push(draft.clone()).unwrap();
    }
    let mut signed = outbox.batch(&log, &no_wraps(), a.id, &a.key, BatchLimits::default()).unwrap();
    signed.swap(0, 1);
    assert_eq!(outbox.stage_submission(signed.clone()), Err(OutboxError::InvalidSubmission));
    signed.swap(0, 1);
    outbox.stage_submission(signed.clone()).unwrap();
    assert_eq!(outbox.acknowledge(1), Err(OutboxError::SubmissionPending));
    assert_eq!(outbox.discard_oldest(), None);
    assert_eq!(outbox.discard_item(ItemId([1; 16])), Vec::new());
    log.accept(&signed[0]).unwrap();
    assert_eq!(outbox.settle_submission(&log), Ok(SubmissionProgress::Waiting { accepted: 1 }));
    assert_eq!(outbox.submission(), signed);
    let by_b = sign_next(&log, &b, &item(4, b"another device wrote next"));
    log.accept(&by_b).unwrap();
    assert_eq!(outbox.settle_submission(&log), Ok(SubmissionProgress::Settled { accepted: 1 }));
    assert_eq!(outbox.settle_submission(&log), Ok(SubmissionProgress::Idle));
    assert_eq!(outbox.drafts().cloned().collect::<Vec<_>>(), drafts[1..]);
}

#[test]
fn a_device_add_that_another_device_sent_first_can_be_discarded_so_later_writes_go_out() {
    let (a, b, mut log) = two_devices();
    let c = Device::new(3);
    let add_c = c.add(0);
    let mut outbox = Outbox::default();
    for draft in [add_c.clone(), add_c.clone(), item(1, b"x")] {
        outbox.push(draft).unwrap();
    }
    // The second add of one device in the outbox ends the batch.
    assert_eq!(outbox.batch(&log, &no_wraps(), b.id, &b.key, BatchLimits::default()).unwrap().len(), 1);

    let by_a = sign_next(&log, &a, &add_c);
    log.accept(&by_a).unwrap();
    for _ in 0..2 {
        let refused = outbox.batch(&log, &no_wraps(), b.id, &b.key, BatchLimits::default());
        assert_eq!(refused, Err(OutboxError::Refused(LogError::DeviceAlreadyAdded(c.id))));
        assert_eq!(outbox.discard_oldest(), Some(add_c.clone()));
    }
    let batch = outbox.batch(&log, &no_wraps(), b.id, &b.key, BatchLimits::default()).unwrap();
    assert_eq!(log.accept(&batch[0]), Ok(Accepted::Appended));
    assert_eq!(outbox.bytes(), batch[0].to_bytes().len());
}

#[test]
fn a_recovery_key_the_log_would_refuse_is_refused_and_can_be_discarded() {
    let (a, _, mut log) = two_devices();
    let recovery = WrapSecretKey::from_seed(&[0xEE; 32]);
    let late = EntryDraft::recovery_key(recovery.public_key(), 0);
    let mut outbox = Outbox::default();
    outbox.push(item(1, b"x")).unwrap();
    outbox.push(late.clone()).unwrap();
    outbox.push(item(2, b"x")).unwrap();
    // The vault already holds two entries, so the batch ends before the recovery key.
    let batch = outbox.batch(&log, &no_wraps(), a.id, &a.key, BatchLimits::default()).unwrap();
    assert_eq!(batch.len(), 1);
    log.accept(&batch[0]).unwrap();
    outbox.acknowledge(1).unwrap();

    let refused = outbox.batch(&log, &no_wraps(), a.id, &a.key, BatchLimits::default());
    assert_eq!(refused, Err(OutboxError::Refused(LogError::RecoveryKeyNotAtCreation)));
    assert_eq!(outbox.discard_oldest(), Some(late));
    let batch = outbox.batch(&log, &no_wraps(), a.id, &a.key, BatchLimits::default()).unwrap();
    assert_eq!(log.accept(&batch[0]), Ok(Accepted::Appended));
}

#[test]
fn a_delete_goes_out_after_the_writes_before_it() {
    let (a, _, mut log) = two_devices();
    let id = ItemId([1; 16]);
    let mut rng = TestRng::new(3);
    let context = ItemContext { vault: VAULT, item: id, counter: 1, basis: Basis::default() };
    let key = ItemKey::generate(&mut rng);
    let body = seal_under_vault_key(&mut rng, &VaultKey::from_bytes(&[4; 32]), &context, Class::Settings, 0, &key, b"x").unwrap();
    let version = EntryDraft::item(id, 1, EntryHash::ZERO, body, 0).unwrap();
    let entry = sign_next(&log, &a, &version);
    log.accept(&entry).unwrap();
    let mut tracker = ItemVersions::new(id);
    tracker.apply(&log, &entry).unwrap();
    let states = [(id, tracker)].into_iter().collect();
    let mut outbox = Outbox::default();
    let delete = EntryDraft::delete(version.item_id(), log.len(), 0);
    for draft in [item(2, b"y"), delete.clone(), item(1, b"z")] {
        outbox.push(draft).unwrap();
    }
    // Only the item's versions leave the outbox with it; the delete still goes out.
    assert_eq!(outbox.discard_item(version.item_id()), [item(1, b"z")]);
    let batch = outbox.batch_with_item_states(&log, &no_wraps(), a.id, &a.key, BatchLimits::default(), &states).unwrap();
    assert_eq!(batch.iter().map(|e| e.header().kind).collect::<Vec<_>>(), [EntryKind::Item, EntryKind::Delete]);
    assert_eq!(batch[1].body(), delete.body());
    for entry in &batch {
        assert_eq!(log.accept(entry), Ok(Accepted::Appended));
    }
}

#[test]
fn a_delete_the_log_would_refuse_ends_the_batch_and_can_be_discarded() {
    let (a, _, log) = two_devices();
    let mut outbox = Outbox::default();
    // At sequence 3 the bound is one too high.
    let early = EntryDraft::delete(ItemId([1; 16]), log.len() + 2, 0);
    for draft in [item(2, b"y"), early.clone(), item(3, b"z")] {
        outbox.push(draft).unwrap();
    }
    let send = |outbox: &Outbox, log: &Log| outbox.batch(log, &no_wraps(), a.id, &a.key, BatchLimits::default());
    let mut log = log;
    let batch = send(&outbox, &log).unwrap();
    assert_eq!(batch.len(), 1);
    outbox.acknowledge(1).unwrap();
    // Before the acknowledged write is in the log, the delete would be at sequence 2.
    assert_eq!(send(&outbox, &log), Err(OutboxError::Refused(LogError::BadDelete)));
    log.accept(&batch[0]).unwrap();
    assert_eq!(send(&outbox, &log), Err(OutboxError::Refused(LogError::BadDelete)));
    assert_eq!(outbox.discard_oldest(), Some(early));
    assert_eq!(send(&outbox, &log).unwrap()[0].header().item, ItemId([3; 16]));
}

#[test]
fn a_vault_can_be_created_with_its_recovery_key_from_one_batch() {
    let (a, b) = (Device::new(1), Device::new(2));
    let mut log = Log::new(VAULT, a.id, a.key.verifying_key());
    let recovery = WrapSecretKey::from_seed(&[0xEE; 32]);
    let mut outbox = Outbox::default();
    outbox.push(a.add(0)).unwrap();
    outbox.push(EntryDraft::recovery_key(recovery.public_key(), 0)).unwrap();
    // A device whose wrap key is the recovery key set earlier in the same batch ends the batch.
    outbox.push(EntryDraft::device_add(b.id, &b.key.verifying_key(), recovery.public_key(), 0)).unwrap();
    let batch = outbox.batch(&log, &no_wraps(), a.id, &a.key, BatchLimits::default()).unwrap();
    assert_eq!(batch.len(), 2);
    for entry in &batch {
        assert_eq!(log.accept(entry), Ok(Accepted::Appended));
    }
    outbox.acknowledge(2).unwrap();
    assert_eq!(log.recovery_key(), Some(recovery.public_key()));
    let refused = outbox.batch(&log, &no_wraps(), a.id, &a.key, BatchLimits::default());
    assert_eq!(refused, Err(OutboxError::Refused(LogError::KeyAlreadyAdded)));
}

#[test]
fn a_draft_that_cannot_be_the_first_entry_of_an_empty_log_is_refused() {
    let a = Device::new(1);
    let b = Device::new(2);
    let log = Log::new(VAULT, a.id, a.key.verifying_key());
    let refused = Err(OutboxError::Refused(LogError::BadFirstEntry));
    for draft in [item(1, b"x"), b.add(0), EntryDraft::recovery_key(b.wrap.public_key(), 0)] {
        let mut outbox = Outbox::default();
        outbox.push(draft).unwrap();
        assert_eq!(outbox.batch(&log, &no_wraps(), a.id, &a.key, BatchLimits::default()), refused);
    }
}

#[test]
fn a_batch_stops_at_its_entry_and_byte_bounds_but_always_holds_one_entry() {
    let (a, _, log) = two_devices();
    let mut outbox = Outbox::default();
    for n in 0..40 {
        outbox.push(item(n, b"x")).unwrap();
    }
    assert_eq!(outbox.batch(&log, &no_wraps(), a.id, &a.key, BatchLimits::default()).unwrap().len(), 32);

    let one = outbox.drafts().next().unwrap().entry_len();
    let two = BatchLimits { max_entries: 32, max_bytes: 2 * one };
    assert_eq!(outbox.batch(&log, &no_wraps(), a.id, &a.key, two).unwrap().len(), 2);
    let tiny = BatchLimits { max_entries: 32, max_bytes: 1 };
    assert_eq!(outbox.batch(&log, &no_wraps(), a.id, &a.key, tiny).unwrap().len(), 1);
    let none = BatchLimits { max_entries: 0, max_bytes: usize::MAX };
    assert_eq!(outbox.batch(&log, &no_wraps(), a.id, &a.key, none).unwrap().len(), 1);
}

#[test]
fn a_full_outbox_refuses_a_write_and_keeps_every_write_it_holds() {
    let mut by_count = Outbox::new(OutboxLimits { max_drafts: 2, max_bytes: usize::MAX });
    by_count.push(item(1, b"x")).unwrap();
    by_count.push(item(2, b"x")).unwrap();
    assert!(matches!(by_count.push(item(3, b"x")), Err(OutboxError::Full { drafts: 2, .. })));
    assert_eq!(by_count.len(), 2);

    let big = EntryDraft::item(ItemId([1; 16]), 1, EntryHash::ZERO, vec![0; MAX_BODY], 0).unwrap();
    let mut by_bytes = Outbox::new(OutboxLimits { max_drafts: 100, max_bytes: big.entry_len() + 10 });
    by_bytes.push(big.clone()).unwrap();
    assert!(matches!(by_bytes.push(big), Err(OutboxError::Full { drafts: 1, .. })));
    assert_eq!(by_bytes.len(), 1);
}

#[test]
fn only_a_device_in_the_vault_with_its_own_key_can_sign_a_batch() {
    let (a, b, log) = two_devices();
    let mut outbox = Outbox::default();
    outbox.push(item(1, b"x")).unwrap();
    let stranger = Device::new(7);
    assert_eq!(outbox.batch(&log, &no_wraps(), stranger.id, &stranger.key, BatchLimits::default()), Err(OutboxError::NotEnrolled(stranger.id)));
    assert_eq!(outbox.batch(&log, &no_wraps(), a.id, &b.key, BatchLimits::default()), Err(OutboxError::NotEnrolled(a.id)));
}

#[test]
fn the_first_device_can_send_the_first_entry_from_its_outbox() {
    let a = Device::new(1);
    let mut log = Log::new(VAULT, a.id, a.key.verifying_key());
    let mut outbox = Outbox::default();
    outbox.push(a.add(0)).unwrap();
    let batch = outbox.batch(&log, &no_wraps(), a.id, &a.key, BatchLimits::default()).unwrap();
    assert_eq!(log.accept(&batch[0]), Ok(Accepted::Appended));
}

#[test]
fn acknowledging_more_than_the_outbox_holds_is_refused() {
    let mut outbox = Outbox::default();
    outbox.push(item(1, b"x")).unwrap();
    assert_eq!(outbox.acknowledge(2), Err(OutboxError::AcknowledgedTooMany { acknowledged: 2, held: 1 }));
    assert_eq!(outbox.len(), 1);
}

/// A vault created by `a` with a recovery key, with `b` added; `a` writes items wrapped to every
/// enrolled device from its own copy of the log, and the back end's copy may move on first.
struct Wrapped {
    a: Device,
    b: Device,
    key: ItemKey,
    /// The back end's log.
    log: Log,
    /// `a`'s log.
    a_log: Log,
    store: WrapStore,
}

const ITEM: ItemId = ItemId([0x33; 16]);

fn wrapped() -> Wrapped {
    let (a, b) = (Device::new(1), Device::new(2));
    let (mut log, mut entries) = new_log(&a);
    let recovery = WrapSecretKey::from_seed(&[0xEE; 32]);
    let set = sign_next(&log, &a, &EntryDraft::recovery_key(recovery.public_key(), 0));
    append(&mut log, &mut entries, set);
    let add = sign_next(&log, &a, &b.add(0));
    append(&mut log, &mut entries, add);
    let a_log = log.clone();
    Wrapped { a, b, key: ItemKey::generate(&mut TestRng::new(9)), log, a_log, store: WrapStore::new(VAULT) }
}

impl Wrapped {
    /// Seals `text` as version `counter` of the item for every enrolled device, wraps its key to
    /// the devices in `a`'s log, keeps the wraps, and returns the draft.
    fn draft(&mut self, counter: u64, text: &[u8]) -> EntryDraft {
        let mut rng = TestRng::new(counter as u8);
        let context = ItemContext { vault: VAULT, item: ITEM, counter, basis: Basis::default() };
        let body = seal_wrapped(&mut rng, &context, Class::Secret, 0, &Scope::AllDevices, &self.key, text).unwrap();
        let wrap_set = self.wrap(counter);
        EntryDraft::item(ITEM, counter, wrap_set, body, 0).unwrap()
    }

    /// Wraps the item key to the devices in `a`'s log, keeps the wraps, and returns their hash.
    fn wrap(&mut self, seed: u64) -> EntryHash {
        let writer = Writer { log: &self.a_log, device: self.a.id, signing_key: &self.a.key, epoch: 0 };
        let wraps = wrap_to_scope(&mut TestRng::new(100 + seed as u8), &writer, ITEM, 0, &Scope::AllDevices, &self.key).unwrap();
        self.store.insert(ITEM, wraps).unwrap()
    }

    /// `by` adds `device` on the back end, and `a` fetches the entry.
    fn add_elsewhere(&mut self, by: &Device, device: &Device) {
        let add = sign_next(&self.log, by, &device.add(0));
        self.log.accept(&add).unwrap();
        self.a_log.accept(&add).unwrap();
    }

    fn batch(&self, outbox: &Outbox) -> Result<Vec<craft_vault::Entry>, OutboxError> {
        outbox.batch(&self.a_log, &self.store, self.a.id, &self.a.key, BatchLimits::default())
    }

    /// Sends `outbox`'s next batch: the back end and `a` accept it, and `a` acknowledges it.
    fn send(&mut self, outbox: &mut Outbox) -> Vec<craft_vault::Entry> {
        let batch = self.batch(outbox).unwrap();
        for entry in &batch {
            assert_eq!(self.log.accept(entry), Ok(Accepted::Appended));
            self.a_log.accept(entry).unwrap();
        }
        outbox.acknowledge(batch.len()).unwrap();
        batch
    }
}

fn ids(devices: &[&Device]) -> BTreeSet<DeviceId> {
    devices.iter().map(|d| d.id).collect()
}

#[test]
fn a_draft_wrapped_before_another_devices_add_is_held_back_until_it_is_wrapped_again() {
    let mut v = wrapped();
    let c = Device::new(3);
    let mut outbox = Outbox::default();
    let draft = v.draft(1, b"written before c joined");
    outbox.push(draft.clone()).unwrap();

    // b adds c on the back end, and a fetches the add before it sends.
    v.add_elsewhere(&Device::new(2), &c);
    assert_eq!(v.batch(&outbox), Err(OutboxError::StaleWraps(ITEM)));
    assert_eq!(outbox.stale(&v.a_log, &v.store), [StaleDraft { index: 0, item: ITEM, missing: ids(&[&c]) }]);

    // What the outbox held back: signed after the add with its old wraps, the entry is refused.
    let unchecked = sign_next(&v.a_log, &v.a, &draft);
    let mut with_old = v.log.clone();
    with_old.accept(&unchecked).unwrap();
    assert_eq!(check_wraps(&with_old, &unchecked, v.store.wraps(ITEM, draft.wrap_set())), Err(ItemError::RecipientMissing(Recipient::Device(c.id))));

    let wrap_set = v.wrap(2);
    outbox.replace_wrap_set(0, wrap_set).unwrap();
    assert_eq!(outbox.drafts().next().unwrap().body(), draft.body());
    assert_eq!(outbox.bytes(), draft.entry_len());
    assert!(outbox.stale(&v.a_log, &v.store).is_empty());
    let sent = v.send(&mut outbox);
    assert!(check_wraps(&v.log, &sent[0], v.store.wraps(ITEM, wrap_set)).is_ok());
    let opener = Opener { log: &v.log, holder: Holder::Device(c.id, &c.wrap), vault_key: None, min_epoch: 0 };
    let opened = open_item(&opener, &sent[0], v.store.wraps(ITEM, wrap_set)).unwrap();
    assert_eq!(&opened.plaintext[..], b"written before c joined");
}

#[test]
fn a_stale_draft_is_wrapped_again_with_its_item_key_restored_after_a_restart() {
    let mut v = wrapped();
    let c = Device::new(3);
    let mut outbox = Outbox::default();
    outbox.push(v.draft(1, b"kept across a restart")).unwrap();
    let saved = v.key.to_bytes();
    // The process restarts: the generated key is gone, and the saved bytes restore it.
    v.key = ItemKey::from_bytes(&saved);
    drop(saved);

    v.add_elsewhere(&Device::new(2), &c);
    assert_eq!(v.batch(&outbox), Err(OutboxError::StaleWraps(ITEM)));
    let wrap_set = v.wrap(2);
    outbox.replace_wrap_set(0, wrap_set).unwrap();
    let sent = v.send(&mut outbox);
    let opener = Opener { log: &v.log, holder: Holder::Device(c.id, &c.wrap), vault_key: None, min_epoch: 0 };
    let opened = open_item(&opener, &sent[0], v.store.wraps(ITEM, wrap_set)).unwrap();
    assert_eq!(&opened.plaintext[..], b"kept across a restart");
}

#[test]
fn a_draft_wrapped_again_between_two_device_adds_is_held_back_again() {
    let mut v = wrapped();
    let (c, d) = (Device::new(3), Device::new(4));
    let mut outbox = Outbox::default();
    outbox.push(v.draft(1, b"x")).unwrap();
    let b = Device::new(2);
    v.add_elsewhere(&b, &c);
    let knows_c = v.a_log.clone();
    v.add_elsewhere(&b, &d);
    assert_eq!(outbox.stale(&v.a_log, &v.store)[0].missing, ids(&[&c, &d]));

    // Wrapped again from a log that holds c's add and not yet d's.
    let writer = Writer { log: &knows_c, device: v.a.id, signing_key: &v.a.key, epoch: 0 };
    let wraps = wrap_to_scope(&mut TestRng::new(50), &writer, ITEM, 0, &Scope::AllDevices, &v.key).unwrap();
    let wrap_set = v.store.insert(ITEM, wraps).unwrap();
    outbox.replace_wrap_set(0, wrap_set).unwrap();
    assert_eq!(v.batch(&outbox), Err(OutboxError::StaleWraps(ITEM)));
    assert_eq!(outbox.stale(&v.a_log, &v.store)[0].missing, ids(&[&d]));

    let wrap_set = v.wrap(3);
    outbox.replace_wrap_set(0, wrap_set).unwrap();
    let sent = v.send(&mut outbox);
    assert!(check_wraps(&v.log, &sent[0], v.store.wraps(ITEM, wrap_set)).is_ok());
}

#[test]
fn a_draft_written_after_the_add_goes_out_and_a_stale_one_behind_it_waits() {
    let mut v = wrapped();
    let c = Device::new(3);
    let before = v.draft(1, b"before");
    v.add_elsewhere(&Device::new(2), &c);
    let after = v.draft(2, b"after");

    // The stale draft first: nothing goes out.
    let mut outbox = Outbox::default();
    outbox.push(before.clone()).unwrap();
    outbox.push(after.clone()).unwrap();
    assert_eq!(v.batch(&outbox), Err(OutboxError::StaleWraps(ITEM)));
    assert_eq!(outbox.stale(&v.a_log, &v.store).iter().map(|s| s.index).collect::<Vec<_>>(), [0]);

    // The fresh draft first: it goes out, checks, and the stale one waits behind it.
    let mut fresh_first = Outbox::default();
    fresh_first.push(after).unwrap();
    fresh_first.push(before).unwrap();
    let sent = v.send(&mut fresh_first);
    assert_eq!(sent.len(), 1);
    assert!(check_wraps(&v.log, &sent[0], v.store.wraps(ITEM, sent[0].header().wrap_set)).is_ok());
    assert_eq!(fresh_first.len(), 1);
    assert_eq!(fresh_first.stale(&v.a_log, &v.store)[0].missing, ids(&[&c]));
}

#[test]
fn a_device_add_earlier_in_the_outbox_makes_a_later_draft_stale() {
    let mut v = wrapped();
    let c = Device::new(3);
    let mut outbox = Outbox::default();
    outbox.push(c.add(0)).unwrap();
    outbox.push(v.draft(1, b"wrapped before a's own add of c is in the log")).unwrap();
    assert_eq!(outbox.stale(&v.a_log, &v.store), [StaleDraft { index: 1, item: ITEM, missing: ids(&[&c]) }]);
    let sent = v.send(&mut outbox);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].added_device().map(|(d, _)| d), Some(c.id));
    assert_eq!(v.batch(&outbox), Err(OutboxError::StaleWraps(ITEM)));

    let wrap_set = v.wrap(2);
    outbox.replace_wrap_set(0, wrap_set).unwrap();
    let sent = v.send(&mut outbox);
    assert!(check_wraps(&v.log, &sent[0], v.store.wraps(ITEM, wrap_set)).is_ok());
}

#[test]
fn a_write_behind_a_device_add_sent_elsewhere_first_goes_out_after_the_discard_and_a_new_wrap() {
    let mut v = wrapped();
    let c = Device::new(3);
    let mut outbox = Outbox::default();
    outbox.push(c.add(0)).unwrap();
    outbox.push(v.draft(1, b"wrapped before c joined")).unwrap();
    v.add_elsewhere(&Device::new(2), &c);
    assert_eq!(v.batch(&outbox), Err(OutboxError::Refused(LogError::DeviceAlreadyAdded(c.id))));
    outbox.discard_oldest();
    assert_eq!(v.batch(&outbox), Err(OutboxError::StaleWraps(ITEM)));

    let wrap_set = v.wrap(2);
    outbox.replace_wrap_set(0, wrap_set).unwrap();
    let sent = v.send(&mut outbox);
    assert!(check_wraps(&v.log, &sent[0], v.store.wraps(ITEM, wrap_set)).is_ok());
}

#[test]
fn an_empty_outbox_has_nothing_stale_and_an_empty_batch() {
    let mut v = wrapped();
    let outbox = Outbox::default();
    v.add_elsewhere(&Device::new(2), &Device::new(3));
    assert!(outbox.stale(&v.a_log, &v.store).is_empty());
    assert_eq!(v.batch(&outbox), Ok(Vec::new()));
}

#[test]
fn a_draft_whose_wraps_the_store_does_not_hold_is_stale_for_every_device() {
    let mut v = wrapped();
    let mut outbox = Outbox::default();
    let draft = v.draft(1, b"x");
    outbox.push(draft).unwrap();
    let empty = WrapStore::new(VAULT);
    assert_eq!(outbox.stale(&v.a_log, &empty)[0].missing, ids(&[&v.a, &v.b]));
    assert_eq!(outbox.batch(&v.a_log, &empty, v.a.id, &v.a.key, BatchLimits::default()), Err(OutboxError::StaleWraps(ITEM)));
}

#[test]
fn a_device_add_does_not_make_items_under_the_vault_key_or_scoped_to_listed_devices_stale() {
    let mut v = wrapped();
    let mut outbox = Outbox::default();
    let vault_key = VaultKey::from_bytes(&[0x77; 32]);
    let context = ItemContext { vault: VAULT, item: ITEM, counter: 1, basis: Basis::default() };
    let body = seal_under_vault_key(&mut TestRng::new(1), &vault_key, &context, Class::Settings, 0, &v.key, b"x").unwrap();
    outbox.push(EntryDraft::item(ITEM, 1, EntryHash::ZERO, body, 0).unwrap()).unwrap();
    for scope in [Scope::Devices(ids(&[&v.a, &v.b])), Scope::ThisDevice(v.a.id)] {
        let context = ItemContext { vault: VAULT, item: ITEM, counter: 2, basis: Basis::default() };
        let body = seal_wrapped(&mut TestRng::new(2), &context, Class::Secret, 0, &scope, &v.key, b"x").unwrap();
        let writer = Writer { log: &v.a_log, device: v.a.id, signing_key: &v.a.key, epoch: 0 };
        let wraps = wrap_to_scope(&mut TestRng::new(3), &writer, ITEM, 0, &scope, &v.key).unwrap();
        let wrap_set = v.store.insert(ITEM, wraps).unwrap();
        outbox.push(EntryDraft::item(ITEM, 2, wrap_set, body, 0).unwrap()).unwrap();
    }
    v.add_elsewhere(&Device::new(2), &Device::new(3));
    assert!(outbox.stale(&v.a_log, &v.store).is_empty());
    let sent = v.send(&mut outbox);
    assert_eq!(sent.len(), 3);
    for entry in &sent {
        assert!(check_wraps(&v.log, entry, v.store.wraps(ITEM, entry.header().wrap_set)).is_ok());
    }
}

#[test]
fn a_draft_with_a_narrow_scope_is_held_back_when_the_store_does_not_hold_its_wraps() {
    let mut v = wrapped();
    for scope in [Scope::Devices(ids(&[&v.a, &v.b])), Scope::ThisDevice(v.a.id)] {
        let context = ItemContext { vault: VAULT, item: ITEM, counter: 1, basis: Basis::default() };
        let body = seal_wrapped(&mut TestRng::new(2), &context, Class::Secret, 0, &scope, &v.key, b"x").unwrap();
        let writer = Writer { log: &v.a_log, device: v.a.id, signing_key: &v.a.key, epoch: 0 };
        let wraps = wrap_to_scope(&mut TestRng::new(3), &writer, ITEM, 0, &scope, &v.key).unwrap();
        let wrap_set = v.store.insert(ITEM, wraps).unwrap();
        let mut outbox = Outbox::default();
        outbox.push(EntryDraft::item(ITEM, 1, wrap_set, body, 0).unwrap()).unwrap();
        outbox.push(item(2, b"next")).unwrap();
        assert_eq!(v.batch(&outbox).unwrap().len(), 2);

        let missing = match &scope {
            Scope::Devices(list) => list.clone(),
            _ => ids(&[&v.a]),
        };
        let stale = [StaleDraft { index: 0, item: ITEM, missing }];
        assert_eq!(outbox.stale(&v.a_log, &no_wraps()), stale);
        let unrestored = outbox.batch(&v.a_log, &no_wraps(), v.a.id, &v.a.key, BatchLimits::default());
        assert_eq!(unrestored, Err(OutboxError::StaleWraps(ITEM)));

        // Removing a recipient, as a narrowing does, deletes the draft's whole wrap set.
        let removed = if scope == Scope::ThisDevice(v.a.id) { v.a.id } else { v.b.id };
        assert_eq!(v.store.remove_recipient(ITEM, Recipient::Device(removed)), 1);
        assert_eq!(outbox.stale(&v.a_log, &v.store), stale);
        assert_eq!(v.batch(&outbox), Err(OutboxError::StaleWraps(ITEM)));
        assert!(outbox.discard_oldest().is_some());
        assert_eq!(v.batch(&outbox).unwrap().len(), 1);
    }
}

#[test]
fn a_device_add_the_log_would_refuse_does_not_make_a_later_draft_stale() {
    let mut v = wrapped();
    let (a, limit) = (Device::new(1), u8::try_from(MAX_DEVICES).unwrap());
    for n in 3..=limit {
        v.add_elsewhere(&a, &Device::new(n));
    }
    assert_eq!(v.a_log.devices().count(), MAX_DEVICES);
    let mut outbox = Outbox::default();
    outbox.push(Device::new(limit + 1).add(0)).unwrap();
    let draft = v.draft(1, b"x");
    outbox.push(draft).unwrap();
    assert!(outbox.stale(&v.a_log, &v.store).is_empty());
    assert_eq!(v.batch(&outbox), Err(OutboxError::Refused(LogError::TooManyDevices)));
    assert!(outbox.discard_oldest().is_some());
    assert_eq!(v.batch(&outbox).unwrap().len(), 1);
}

#[test]
fn a_draft_that_cannot_open_an_empty_log_is_refused_before_its_wraps_are_checked() {
    let mut v = wrapped();
    let empty = Log::new(VAULT, v.a.id, v.a.key.verifying_key());
    let scope = Scope::ThisDevice(v.a.id);
    let context = ItemContext { vault: VAULT, item: ITEM, counter: 1, basis: Basis::default() };
    let body = seal_wrapped(&mut TestRng::new(2), &context, Class::Secret, 0, &scope, &v.key, b"x").unwrap();
    let mut outbox = Outbox::default();
    outbox.push(EntryDraft::item(ITEM, 1, EntryHash([1; 32]), body, 0).unwrap()).unwrap();
    let refused = outbox.batch(&empty, &no_wraps(), v.a.id, &v.a.key, BatchLimits::default());
    assert_eq!(refused, Err(OutboxError::Refused(LogError::BadFirstEntry)));
    assert!(outbox.stale(&empty, &no_wraps()).is_empty());

    // The add of device 3 cannot be the first entry, so only a's add counts for the draft after both.
    let mut outbox = Outbox::default();
    outbox.push(Device::new(3).add(0)).unwrap();
    outbox.push(v.a.add(0)).unwrap();
    let draft = v.draft(1, b"x");
    outbox.push(draft).unwrap();
    assert_eq!(outbox.stale(&empty, &no_wraps()), [StaleDraft { index: 2, item: ITEM, missing: ids(&[&v.a]) }]);
}

#[test]
fn discarding_an_item_removes_its_later_drafts_whose_counters_every_device_would_refuse() {
    let mut v = wrapped();
    let mut outbox = Outbox::default();
    let narrowed = v.draft(1, b"written before a narrowing");
    let later = v.draft(2, b"written after it");
    let other = item(7, b"x");
    for draft in [&narrowed, &other, &later] {
        outbox.push(draft.clone()).unwrap();
    }
    v.store.restore_removed(ITEM, narrowed.wrap_set());
    assert_eq!(v.batch(&outbox), Err(OutboxError::StaleWraps(ITEM)));

    // What the later draft would become if only the first one were removed.
    let mut alone = v.a_log.clone();
    let skipping = sign_next(&alone, &v.a, &later);
    alone.accept(&skipping).unwrap();
    assert_eq!(ItemVersions::new(ITEM).apply(&alone, &skipping), Err(MergeError::CounterSkipsAhead));

    assert_eq!(outbox.discard_item(ITEM), [narrowed, later]);
    assert_eq!(outbox.drafts().collect::<Vec<_>>(), [&other]);
    assert_eq!(outbox.bytes(), other.entry_len());
    assert!(outbox.discard_item(ITEM).is_empty());

    let mut versions = ItemVersions::new(ITEM);
    v.key = ItemKey::generate(&mut TestRng::new(10));
    let again = v.draft(versions.next_counter(None).unwrap(), b"written after it");
    outbox.push(again).unwrap();
    let sent = v.send(&mut outbox);
    assert_eq!(versions.apply(&v.log, &sent[1]), Ok(()));
}

#[test]
fn only_a_held_item_draft_takes_a_new_wrap_set() {
    let mut outbox = Outbox::default();
    outbox.push(Device::new(3).add(0)).unwrap();
    outbox.push(item(1, b"x")).unwrap();
    let bytes = outbox.bytes();
    assert_eq!(outbox.replace_wrap_set(2, EntryHash([1; 32])), Err(OutboxError::NoDraft { index: 2, held: 2 }));
    assert_eq!(outbox.replace_wrap_set(0, EntryHash([1; 32])), Err(OutboxError::NotAnItem(0)));
    assert_eq!(outbox.drafts().next().unwrap().wrap_set(), EntryHash::ZERO);
    outbox.replace_wrap_set(1, EntryHash([2; 32])).unwrap();
    assert_eq!(outbox.drafts().nth(1).unwrap().wrap_set(), EntryHash([2; 32]));
    assert_eq!((outbox.len(), outbox.bytes()), (2, bytes));
}
