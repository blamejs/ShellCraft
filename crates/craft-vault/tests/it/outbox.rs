use craft_vault::{Accepted, BatchLimits, EntryDraft, EntryHash, ItemId, Log, LogError, MAX_BODY, Outbox, OutboxError, OutboxLimits};

use crate::support::{Device, VAULT, append, item, new_log, sign_next};

fn two_devices() -> (Device, Device, Log) {
    let a = Device::new(1);
    let b = Device::new(2);
    let (mut log, mut entries) = new_log(&a);
    let add = sign_next(&log, &a, &EntryDraft::device_add(b.id, &b.key.verifying_key(), 0));
    append(&mut log, &mut entries, add);
    (a, b, log)
}

#[test]
fn drafts_go_out_in_order_and_leave_once_acknowledged() {
    let (a, _, mut log) = two_devices();
    let mut outbox = Outbox::default();
    for n in 1..=3 {
        outbox.push(item(n, b"x")).unwrap();
    }
    let batch = outbox.batch(&log, a.id, &a.key, BatchLimits::default()).unwrap();
    assert_eq!(batch.len(), 3);
    let items: Vec<ItemId> = batch.iter().map(|e| e.header().item).collect();
    assert_eq!(items, [ItemId([1; 16]), ItemId([2; 16]), ItemId([3; 16])]);
    // The back end accepts the first two.
    for entry in &batch[..2] {
        assert_eq!(log.accept(entry), Ok(Accepted::Appended));
    }
    outbox.acknowledge(2).unwrap();
    assert_eq!(outbox.len(), 1);
    let rest = outbox.batch(&log, a.id, &a.key, BatchLimits::default()).unwrap();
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
    let stale = outbox.batch(&a_log, a.id, &a.key, BatchLimits::default()).unwrap();

    // b appends first; the back end's log moves on.
    let by_b = sign_next(&log, &b, &item(2, b"b wrote first"));
    log.accept(&by_b).unwrap();
    assert!(matches!(log.accept(&stale[0]), Err(LogError::Fork { .. })));

    // a fetches b's entry, then signs its outbox again.
    a_log.accept(&by_b).unwrap();
    let fresh = outbox.batch(&a_log, a.id, &a.key, BatchLimits::default()).unwrap();
    assert_eq!(fresh[0].header().previous, by_b.hash());
    assert_eq!(fresh[0].body(), stale[0].body());
    assert_eq!(log.accept(&fresh[0]), Ok(Accepted::Appended));
}

#[test]
fn a_device_add_that_another_device_sent_first_can_be_discarded_so_later_writes_go_out() {
    let (a, b, mut log) = two_devices();
    let c = Device::new(3);
    let add_c = EntryDraft::device_add(c.id, &c.key.verifying_key(), 0);
    let mut outbox = Outbox::default();
    for draft in [add_c.clone(), add_c.clone(), item(1, b"x")] {
        outbox.push(draft).unwrap();
    }
    // The second add of one device in the outbox ends the batch.
    assert_eq!(outbox.batch(&log, b.id, &b.key, BatchLimits::default()).unwrap().len(), 1);

    let by_a = sign_next(&log, &a, &add_c);
    log.accept(&by_a).unwrap();
    for _ in 0..2 {
        let refused = outbox.batch(&log, b.id, &b.key, BatchLimits::default());
        assert_eq!(refused, Err(OutboxError::Refused(LogError::DeviceAlreadyAdded(c.id))));
        assert_eq!(outbox.discard_oldest(), Some(add_c.clone()));
    }
    let batch = outbox.batch(&log, b.id, &b.key, BatchLimits::default()).unwrap();
    assert_eq!(log.accept(&batch[0]), Ok(Accepted::Appended));
    assert_eq!(outbox.bytes(), batch[0].to_bytes().len());
}

#[test]
fn a_draft_that_cannot_be_the_first_entry_of_an_empty_log_is_refused() {
    let a = Device::new(1);
    let b = Device::new(2);
    let log = Log::new(VAULT, a.id, a.key.verifying_key());
    let refused = Err(OutboxError::Refused(LogError::BadFirstEntry));
    for draft in [item(1, b"x"), EntryDraft::device_add(b.id, &b.key.verifying_key(), 0)] {
        let mut outbox = Outbox::default();
        outbox.push(draft).unwrap();
        assert_eq!(outbox.batch(&log, a.id, &a.key, BatchLimits::default()), refused);
    }
}

#[test]
fn a_batch_stops_at_its_entry_and_byte_bounds_but_always_holds_one_entry() {
    let (a, _, log) = two_devices();
    let mut outbox = Outbox::default();
    for n in 0..40 {
        outbox.push(item(n, b"x")).unwrap();
    }
    assert_eq!(outbox.batch(&log, a.id, &a.key, BatchLimits::default()).unwrap().len(), 32);

    let one = outbox.drafts().next().unwrap().entry_len();
    let two = BatchLimits { max_entries: 32, max_bytes: 2 * one };
    assert_eq!(outbox.batch(&log, a.id, &a.key, two).unwrap().len(), 2);
    let tiny = BatchLimits { max_entries: 32, max_bytes: 1 };
    assert_eq!(outbox.batch(&log, a.id, &a.key, tiny).unwrap().len(), 1);
    let none = BatchLimits { max_entries: 0, max_bytes: usize::MAX };
    assert_eq!(outbox.batch(&log, a.id, &a.key, none).unwrap().len(), 1);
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
    assert_eq!(outbox.batch(&log, stranger.id, &stranger.key, BatchLimits::default()), Err(OutboxError::NotEnrolled(stranger.id)));
    assert_eq!(outbox.batch(&log, a.id, &b.key, BatchLimits::default()), Err(OutboxError::NotEnrolled(a.id)));
}

#[test]
fn the_first_device_can_send_the_first_entry_from_its_outbox() {
    let a = Device::new(1);
    let mut log = Log::new(VAULT, a.id, a.key.verifying_key());
    let mut outbox = Outbox::default();
    outbox.push(EntryDraft::device_add(a.id, &a.key.verifying_key(), 0)).unwrap();
    let batch = outbox.batch(&log, a.id, &a.key, BatchLimits::default()).unwrap();
    assert_eq!(log.accept(&batch[0]), Ok(Accepted::Appended));
}

#[test]
fn acknowledging_more_than_the_outbox_holds_is_refused() {
    let mut outbox = Outbox::default();
    outbox.push(item(1, b"x")).unwrap();
    assert_eq!(outbox.acknowledge(2), Err(OutboxError::AcknowledgedTooMany { acknowledged: 2, held: 1 }));
    assert_eq!(outbox.len(), 1);
}
