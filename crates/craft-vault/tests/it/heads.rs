use craft_vault::{
    Comparison, Entry, EntryHash, FRESH_HEAD_MS, FUTURE_SKEW_MS, HEAD_LEN, HeadBook, HeadError, Log, MAX_DEFERRED_HEADS, Position, Recorded,
    SignedHead, VaultId, ViewCheck,
};

use crate::support::{Device, VAULT, append, item, new_log, sign_next};

const NOW: u64 = 1_800_000_000_000;
const HOUR: u64 = 60 * 60 * 1000;

/// A log with devices `a` and `b` and three items after the adds.
fn two_devices() -> (Device, Device, Log, Vec<Entry>) {
    let a = Device::new(1);
    let b = Device::new(2);
    let (mut log, mut entries) = new_log(&a);
    let add = sign_next(&log, &a, &b.add(0));
    append(&mut log, &mut entries, add);
    for n in 1..=3 {
        let e = sign_next(&log, &a, &item(n, b"x"));
        append(&mut log, &mut entries, e);
    }
    (a, b, log, entries)
}

fn head_of(device: &Device, log: &Log, time_ms: u64) -> SignedHead {
    SignedHead::sign(VAULT, device.id, log.head().unwrap(), time_ms, &device.key)
}

fn record(book: &mut HeadBook, log: &Log, head: SignedHead) -> Result<Recorded, HeadError> {
    book.record(log, head, NOW)
}

fn report(book: &HeadBook, log: &Log, own: &Device, back_end: Option<Option<Position>>) -> craft_vault::HeadReport {
    book.report(log, own.id, back_end, NOW, FRESH_HEAD_MS)
}

#[test]
fn a_head_reads_back_and_verifies_only_against_its_device() {
    let (a, b, log, _) = two_devices();
    let head = head_of(&b, &log, NOW);
    let bytes = head.to_bytes();
    assert_eq!(bytes.len(), HEAD_LEN);
    let read = SignedHead::from_bytes(&bytes).unwrap();
    assert_eq!(read, head);
    assert!(read.signed_by(&b.key.verifying_key()));
    assert!(!read.signed_by(&a.key.verifying_key()));
}

#[test]
fn a_recent_matching_head_from_another_device_confirms_the_view() {
    let (a, b, log, _) = two_devices();
    let mut book = HeadBook::new(VAULT);
    assert_eq!(record(&mut book, &log, head_of(&b, &log, NOW - HOUR)), Ok(Recorded::Kept));
    let r = report(&book, &log, &a, None);
    assert_eq!(r.view, ViewCheck::Confirmed { device: b.id, age_ms: HOUR });
    assert!(r.forked.is_empty() && r.ahead.is_empty() && r.withheld_from.is_empty());
}

#[test]
fn an_older_head_than_the_allowed_age_leaves_the_view_unconfirmed() {
    let (a, b, log, _) = two_devices();
    let mut book = HeadBook::new(VAULT);
    record(&mut book, &log, head_of(&b, &log, NOW - FRESH_HEAD_MS)).unwrap();
    assert_eq!(report(&book, &log, &a, None).view, ViewCheck::Unconfirmed { newest_age_ms: Some(FRESH_HEAD_MS) });
}

#[test]
fn a_head_stamped_far_in_the_future_confirms_nothing() {
    let (a, b, log, _) = two_devices();
    let mut book = HeadBook::new(VAULT);
    record(&mut book, &log, head_of(&b, &log, NOW + FUTURE_SKEW_MS + 1)).unwrap();
    assert_eq!(report(&book, &log, &a, None).view, ViewCheck::Unconfirmed { newest_age_ms: None });
}

#[test]
fn a_head_within_the_clock_skew_confirms_the_view_with_age_zero() {
    let (a, b, log, _) = two_devices();
    let mut book = HeadBook::new(VAULT);
    record(&mut book, &log, head_of(&b, &log, NOW + FUTURE_SKEW_MS)).unwrap();
    assert_eq!(report(&book, &log, &a, None).view, ViewCheck::Confirmed { device: b.id, age_ms: 0 });
}

#[test]
fn this_devices_own_head_never_confirms_its_view() {
    let (a, _, log, _) = two_devices();
    let mut book = HeadBook::new(VAULT);
    record(&mut book, &log, head_of(&a, &log, NOW)).unwrap();
    assert_eq!(report(&book, &log, &a, None).view, ViewCheck::Unconfirmed { newest_age_ms: None });
}

#[test]
fn a_vault_with_one_device_reports_that_no_other_device_can_confirm() {
    let a = Device::new(1);
    let (log, _) = new_log(&a);
    assert_eq!(report(&HeadBook::new(VAULT), &log, &a, None).view, ViewCheck::SingleDevice);
}

#[test]
fn a_log_from_before_a_known_device_was_added_is_not_a_single_device_vault() {
    let (a, b, log, _) = two_devices();
    let book = book_with(&log, head_of(&b, &log, NOW));
    let (old, _) = new_log(&a);
    assert_eq!(report(&book, &old, &a, None).view, ViewCheck::Unconfirmed { newest_age_ms: None });
}

#[test]
fn an_empty_log_leaves_the_view_unconfirmed() {
    let a = Device::new(1);
    let log = Log::new(VAULT, a.id, a.key.verifying_key());
    assert_eq!(report(&HeadBook::new(VAULT), &log, &a, None).view, ViewCheck::Unconfirmed { newest_age_ms: None });
}

#[test]
fn a_head_that_names_another_entry_at_a_held_sequence_is_a_fork() {
    let (a, b, log, entries) = two_devices();
    let rival = Position { sequence: 3, hash: EntryHash([1; 32]) };
    let mut book = HeadBook::new(VAULT);
    record(&mut book, &log, SignedHead::sign(VAULT, b.id, rival, NOW, &b.key)).unwrap();
    let r = report(&book, &log, &a, None);
    assert_eq!(r.forked, vec![b.id]);
    assert!(matches!(r.view, ViewCheck::Unconfirmed { .. }));
    assert_ne!(entries[3].hash(), rival.hash);
}

#[test]
fn a_back_end_behind_another_devices_head_is_withholding_entries() {
    let (a, b, log, entries) = two_devices();
    let mut book = HeadBook::new(VAULT);
    record(&mut book, &log, head_of(&b, &log, NOW)).unwrap();
    let shown = Position { sequence: 2, hash: entries[2].hash() };
    let r = report(&book, &log, &a, Some(Some(shown)));
    assert_eq!(r.withheld_from, vec![b.id]);
    assert_eq!(r.back_end, Some(Comparison::Behind));
    let r = report(&book, &log, &a, Some(None));
    assert_eq!(r.withheld_from, vec![b.id]);
    let r = report(&book, &log, &a, Some(log.head()));
    assert!(r.withheld_from.is_empty());
    assert_eq!(r.back_end, Some(Comparison::Same));
}

#[test]
fn a_head_past_the_log_is_reported_as_ahead_and_does_not_confirm() {
    let (a, b, mut log, mut entries) = two_devices();
    // b's log has one more entry than a's.
    let extra = sign_next(&log, &b, &item(9, b"later"));
    let mut b_log = log.clone();
    b_log.accept(&extra).unwrap();
    let mut book = HeadBook::new(VAULT);
    record(&mut book, &log, head_of(&b, &b_log, NOW)).unwrap();
    let r = report(&book, &log, &a, None);
    assert_eq!(r.ahead, vec![b.id]);
    assert!(matches!(r.view, ViewCheck::Unconfirmed { newest_age_ms: Some(0) }));
    // Once a fetches the entry, the same head confirms its view.
    append(&mut log, &mut entries, extra);
    assert_eq!(report(&book, &log, &a, None).view, ViewCheck::Confirmed { device: b.id, age_ms: 0 });
}

#[test]
fn the_book_keeps_each_devices_newest_head_and_refuses_one_that_went_back() {
    let (_, b, log, entries) = two_devices();
    let mut book = HeadBook::new(VAULT);
    record(&mut book, &log, head_of(&b, &log, NOW)).unwrap();
    assert_eq!(record(&mut book, &log, head_of(&b, &log, NOW - 1)), Ok(Recorded::Older));
    assert_eq!(book.get(b.id).unwrap().time_ms(), NOW);
    let earlier = SignedHead::sign(VAULT, b.id, Position { sequence: 1, hash: entries[1].hash() }, NOW + 1, &b.key);
    assert_eq!(record(&mut book, &log, earlier), Err(HeadError::WentBack(b.id)));
    assert_eq!(book.get(b.id).unwrap().time_ms(), NOW);
}

#[test]
fn a_later_entry_at_a_later_time_replaces_the_kept_head() {
    let (_, b, mut log, mut entries) = two_devices();
    let before = log.head().unwrap();
    let extra = sign_next(&log, &b, &item(9, b"later"));
    append(&mut log, &mut entries, extra);
    let mut book = book_with(&log, SignedHead::sign(VAULT, b.id, before, NOW - HOUR, &b.key));
    assert_eq!(record(&mut book, &log, head_of(&b, &log, NOW - HOUR)), Ok(Recorded::Kept));
    assert_eq!(book.get(b.id).unwrap().position(), log.head().unwrap());
}

#[test]
fn a_head_that_went_back_is_refused_when_the_heads_arrive_in_reverse_order() {
    let (_, b, log, entries) = two_devices();
    let mut book = HeadBook::new(VAULT);
    let earlier = SignedHead::sign(VAULT, b.id, Position { sequence: 1, hash: entries[1].hash() }, NOW + 1, &b.key);
    assert_eq!(record(&mut book, &log, earlier), Ok(Recorded::Kept));
    assert_eq!(record(&mut book, &log, head_of(&b, &log, NOW)), Err(HeadError::WentBack(b.id)));
    assert_eq!(book.get(b.id).unwrap().position().sequence, 1);
}

#[test]
fn a_later_entry_replaces_a_kept_head_stamped_far_in_the_future() {
    let (_, b, log, entries) = two_devices();
    let year = 365 * 24 * HOUR;
    let earlier = SignedHead::sign(VAULT, b.id, Position { sequence: 1, hash: entries[1].hash() }, NOW + year, &b.key);
    let mut book = book_with(&log, earlier);
    assert_eq!(record(&mut book, &log, head_of(&b, &log, NOW)), Ok(Recorded::Kept));
    assert_eq!(book.get(b.id).unwrap().position(), log.head().unwrap());
    // The other way round: a head stamped far in the future that names an earlier entry is set aside.
    let late_earlier = SignedHead::sign(VAULT, b.id, Position { sequence: 1, hash: entries[1].hash() }, NOW + year, &b.key);
    assert_eq!(record(&mut book, &log, late_earlier), Ok(Recorded::Older));
    assert_eq!(book.get(b.id).unwrap().position(), log.head().unwrap());
}

#[test]
fn a_device_that_corrects_a_clock_that_ran_ahead_confirms_views_again() {
    let (a, b, log, _) = two_devices();
    let mut book = HeadBook::new(VAULT);
    let year = 365 * 24 * HOUR;
    record(&mut book, &log, head_of(&b, &log, NOW + year)).unwrap();
    assert_eq!(report(&book, &log, &a, None).view, ViewCheck::Unconfirmed { newest_age_ms: None });
    assert_eq!(record(&mut book, &log, head_of(&b, &log, NOW)), Ok(Recorded::Kept));
    assert_eq!(report(&book, &log, &a, None).view, ViewCheck::Confirmed { device: b.id, age_ms: 0 });
    // A late copy of the head from the fast clock does not undo that.
    assert_eq!(record(&mut book, &log, head_of(&b, &log, NOW + year)), Ok(Recorded::Older));
    assert_eq!(report(&book, &log, &a, None).view, ViewCheck::Confirmed { device: b.id, age_ms: 0 });
}

#[test]
fn a_head_stamped_ahead_confirms_once_this_clock_catches_up() {
    let (a, b, log, _) = two_devices();
    let mut book = HeadBook::new(VAULT);
    let year = 365 * 24 * HOUR;
    record(&mut book, &log, head_of(&b, &log, NOW)).unwrap();
    assert_eq!(record(&mut book, &log, head_of(&b, &log, NOW + year)), Ok(Recorded::Older));
    assert_eq!(book.get(b.id).unwrap().time_ms(), NOW);
    assert_eq!(report(&book, &log, &a, None).view, ViewCheck::Confirmed { device: b.id, age_ms: 0 });
    let later = book.report(&log, a.id, None, NOW + year, FRESH_HEAD_MS);
    assert_eq!(later.view, ViewCheck::Confirmed { device: b.id, age_ms: 0 });
}

#[test]
fn every_head_stamped_ahead_confirms_once_this_clock_catches_up_whatever_the_order() {
    let (a, b, log, _) = two_devices();
    let day = 24 * HOUR;
    for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
        let mut book = HeadBook::new(VAULT);
        for days in order {
            record(&mut book, &log, head_of(&b, &log, NOW + days * day)).unwrap();
        }
        for days in 0..=2 {
            let view = book.report(&log, a.id, None, NOW + days * day, FRESH_HEAD_MS).view;
            assert_eq!(view, ViewCheck::Confirmed { device: b.id, age_ms: 0 }, "order {order:?}, at day {days}");
        }
    }
}

#[test]
fn past_the_limit_the_book_drops_the_earliest_head_stamped_ahead_whatever_the_order() {
    let (a, b, log, _) = two_devices();
    let day = 24 * HOUR;
    let count = MAX_DEFERRED_HEADS as u64 + 1;
    let now_first: Vec<u64> = (0..1).chain((1..=count).rev()).collect();
    let now_last: Vec<u64> = (0..=count).rev().collect();
    let ascending_then_now: Vec<u64> = (1..=count).chain(0..1).collect();
    for order in [now_first, now_last, ascending_then_now] {
        let mut book = HeadBook::new(VAULT);
        for &days in &order {
            record(&mut book, &log, head_of(&b, &log, NOW + days * day)).unwrap();
        }
        for days in 0..=count {
            let view = book.report(&log, a.id, None, NOW + days * day, FRESH_HEAD_MS).view;
            if days == 1 {
                assert!(matches!(view, ViewCheck::Unconfirmed { .. }), "order {order:?}: {view:?}");
            } else {
                assert_eq!(view, ViewCheck::Confirmed { device: b.id, age_ms: 0 }, "order {order:?}, at day {days}");
            }
        }
    }
}

#[test]
fn the_latest_head_this_clock_caught_up_with_replaces_the_kept_head() {
    let (_, b, log, _) = two_devices();
    let mut book = HeadBook::new(VAULT);
    let day = 24 * HOUR;
    record(&mut book, &log, head_of(&b, &log, NOW)).unwrap();
    for n in [3, 1, 2] {
        assert_eq!(record(&mut book, &log, head_of(&b, &log, NOW + n * day)), Ok(Recorded::Older));
    }
    assert_eq!(book.record(&log, head_of(&b, &log, NOW), NOW + 2 * day), Ok(Recorded::Older));
    assert_eq!(book.get(b.id).unwrap().time_ms(), NOW + 2 * day);
}

#[test]
fn a_head_stamped_ahead_counts_for_rollback_once_this_clock_catches_up() {
    let (_, b, mut log, mut entries) = two_devices();
    let mut book = HeadBook::new(VAULT);
    let year = 365 * 24 * HOUR;
    record(&mut book, &log, head_of(&b, &log, NOW)).unwrap();
    assert_eq!(record(&mut book, &log, head_of(&b, &log, NOW + year)), Ok(Recorded::Older));
    let extra = sign_next(&log, &b, &item(9, b"later"));
    append(&mut log, &mut entries, extra);
    assert_eq!(book.record(&log, head_of(&b, &log, NOW + HOUR), NOW + year), Err(HeadError::WentBack(b.id)));
}

#[test]
fn a_head_of_a_later_entry_replaces_both_heads() {
    let (a, b, mut log, mut entries) = two_devices();
    let mut book = HeadBook::new(VAULT);
    let year = 365 * 24 * HOUR;
    record(&mut book, &log, head_of(&b, &log, NOW)).unwrap();
    assert_eq!(record(&mut book, &log, head_of(&b, &log, NOW + year)), Ok(Recorded::Older));
    let extra = sign_next(&log, &b, &item(9, b"later"));
    append(&mut log, &mut entries, extra);
    assert_eq!(record(&mut book, &log, head_of(&b, &log, NOW + year + HOUR)), Ok(Recorded::Kept));
    let later = book.report(&log, a.id, None, NOW + year, FRESH_HEAD_MS);
    assert_eq!(later.view, ViewCheck::Unconfirmed { newest_age_ms: None });
}

#[test]
fn heads_stamped_ahead_do_not_confirm_the_view_of_a_forked_device() {
    let (a, b, log, _) = two_devices();
    let year = 365 * 24 * HOUR;
    let rival = SignedHead::sign(VAULT, b.id, Position { sequence: 3, hash: EntryHash([1; 32]) }, NOW - HOUR, &b.key);
    let mut book = book_with(&log, head_of(&b, &log, NOW));
    assert_eq!(record(&mut book, &log, head_of(&b, &log, NOW + year)), Ok(Recorded::Older));
    assert_eq!(record(&mut book, &log, rival), Ok(Recorded::Forked));
    let later = book.report(&log, a.id, None, NOW + year, FRESH_HEAD_MS);
    assert_eq!(later.forked, vec![b.id]);
    assert_eq!(later.view, ViewCheck::Unconfirmed { newest_age_ms: Some(0) });
}

#[test]
fn two_heads_of_one_device_that_name_different_entries_at_one_sequence_are_a_conflict() {
    let (_, b, log, _) = two_devices();
    let mut book = HeadBook::new(VAULT);
    record(&mut book, &log, head_of(&b, &log, NOW)).unwrap();
    let rival = Position { sequence: log.head().unwrap().sequence, hash: EntryHash([1; 32]) };
    assert_eq!(record(&mut book, &log, SignedHead::sign(VAULT, b.id, rival, NOW + 1, &b.key)), Err(HeadError::Conflict(b.id)));
    assert_eq!(book.get(b.id).unwrap().position(), log.head().unwrap());
}

#[test]
fn an_earlier_head_that_differs_from_the_log_is_a_fork_in_either_arrival_order() {
    let (a, b, log, entries) = two_devices();
    let rival = Position { sequence: 3, hash: EntryHash([1; 32]) };
    let earlier = SignedHead::sign(VAULT, b.id, rival, NOW - HOUR, &b.key);
    assert_ne!(entries[3].hash(), rival.hash);

    let matching = head_of(&b, &log, NOW - 1);
    for (first, second) in [(matching, earlier), (earlier, matching)] {
        let mut book = book_with(&log, first);
        assert_eq!(record(&mut book, &log, second), Ok(Recorded::Forked));
        // The later head stays the kept one, so it still shows what a back end withholds.
        let r = report(&book, &log, &a, Some(Some(Position { sequence: 3, hash: entries[3].hash() })));
        assert_eq!(r.forked, vec![b.id]);
        assert_eq!(r.withheld_from, vec![b.id]);
        assert!(matches!(r.view, ViewCheck::Unconfirmed { .. }));

        // A newer head that matches the log does not clear the fork.
        assert_eq!(record(&mut book, &log, head_of(&b, &log, NOW)), Ok(Recorded::Kept));
        let r = report(&book, &log, &a, None);
        assert_eq!(r.forked, vec![b.id]);
        assert!(matches!(r.view, ViewCheck::Unconfirmed { .. }));
    }
}

fn book_with(log: &Log, head: SignedHead) -> HeadBook {
    let mut book = HeadBook::new(VAULT);
    record(&mut book, log, head).unwrap();
    book
}

#[test]
fn a_head_is_refused_unless_a_device_in_the_vault_signed_it() {
    let (_, b, log, _) = two_devices();
    let stranger = Device::new(7);
    let mut book = HeadBook::new(VAULT);
    assert_eq!(record(&mut book, &log, head_of(&stranger, &log, NOW)), Err(HeadError::UnknownDevice(stranger.id)));
    let forged = SignedHead::sign(VAULT, b.id, log.head().unwrap(), NOW, &stranger.key);
    assert_eq!(record(&mut book, &log, forged), Err(HeadError::BadSignature));
    let other_vault = SignedHead::sign(VaultId([3; 16]), b.id, log.head().unwrap(), NOW, &b.key);
    assert_eq!(record(&mut book, &log, other_vault), Err(HeadError::WrongVault));
    assert!(book.get(b.id).is_none());
}

/// Two branches of one vault after its first entry: `a` adds `b` with its key on the first, and a
/// device with `b`'s id and another key on the second.
fn branches_that_add_one_device_with_two_keys() -> (Device, Device, Device, Log, Log) {
    let a = Device::new(1);
    let b = Device::new(2);
    let impostor = Device { id: b.id, ..Device::new(9) };
    let (mut first, mut first_entries) = new_log(&a);
    let (mut second, mut second_entries) = new_log(&a);
    let add = sign_next(&first, &a, &b.add(0));
    append(&mut first, &mut first_entries, add);
    let add = sign_next(&second, &a, &impostor.add(0));
    append(&mut second, &mut second_entries, add);
    (a, b, impostor, first, second)
}

#[test]
fn a_head_against_a_log_that_holds_another_key_for_its_device_is_a_fork_and_confirms_nothing() {
    let (a, b, _, first, second) = branches_that_add_one_device_with_two_keys();
    let genesis = Position { sequence: 0, hash: first.hash_at(0).unwrap() };
    assert_eq!(second.hash_at(0), Some(genesis.hash));
    let book = book_with(&first, SignedHead::sign(VAULT, b.id, genesis, NOW, &b.key));
    let r = report(&book, &first, &a, None);
    assert_eq!(r.view, ViewCheck::Confirmed { device: b.id, age_ms: 0 });
    assert!(r.forked.is_empty());
    let r = report(&book, &second, &a, None);
    assert_eq!(r.view, ViewCheck::Unconfirmed { newest_age_ms: None });
    assert_eq!(r.forked, vec![b.id]);

    // A head that names an entry the second log holds with another hash is a fork there too.
    let book = book_with(&first, head_of(&b, &first, NOW));
    assert_eq!(report(&book, &second, &a, None).forked, vec![b.id]);
}

#[test]
fn a_head_verified_with_another_key_than_the_kept_heads_is_refused() {
    let (_, b, impostor, first, second) = branches_that_add_one_device_with_two_keys();
    let mut book = book_with(&first, head_of(&b, &first, NOW));
    let rival = head_of(&impostor, &second, NOW + 1);
    assert_eq!(record(&mut book, &second, rival), Err(HeadError::KeyChanged(b.id)));
    assert_eq!(book.get(b.id).unwrap().position(), first.head().unwrap());
}

#[test]
fn a_book_holds_the_heads_of_one_vault_only() {
    let (a, b, log, _) = two_devices();
    let mut book = HeadBook::new(VAULT);
    record(&mut book, &log, head_of(&b, &log, NOW)).unwrap();

    // The same devices in another vault: its log and heads stay out of this book.
    let other = VaultId([3; 16]);
    let mut other_log = Log::new(other, a.id, a.key.verifying_key());
    for draft in [a.add(0), b.add(0)] {
        let (sequence, previous) = other_log.head().map_or((0, EntryHash::ZERO), |h| (h.sequence + 1, h.hash));
        other_log.accept(&Entry::sign(other, sequence, previous, a.id, &a.key, &draft)).unwrap();
    }
    let other_head = SignedHead::sign(other, b.id, other_log.head().unwrap(), NOW + 1, &b.key);
    assert_eq!(record(&mut book, &other_log, other_head), Err(HeadError::WrongVault));
    assert_eq!(book.get(b.id).unwrap().position(), log.head().unwrap());
    let r = report(&book, &other_log, &a, None);
    assert!(r.forked.is_empty() && r.ahead.is_empty());
    assert_eq!(r.view, ViewCheck::Unconfirmed { newest_age_ms: None });
}
