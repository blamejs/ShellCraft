use craft_accounts::{AccountState, BlockKind, LimitRecord, MeterId, SyncedState, Timestamp, Toggle};

fn t(secs: i64) -> Timestamp {
    Timestamp::from_unix_millis(secs * 1000)
}

fn meter(name: &str) -> MeterId {
    MeterId::new(name).unwrap()
}

fn mark(stamp: i64, until: i64, kind: BlockKind) -> LimitRecord {
    LimitRecord::Mark { stamp: t(stamp), until: t(until), kind }
}

fn end(stamp: i64) -> LimitRecord {
    LimitRecord::End { stamp: t(stamp) }
}

/// Three devices' copies, with records that tie on the stamp, on `until` and on everything but
/// the kind, so every tie rule decides some field.
fn copies() -> [SyncedState; 3] {
    let (short, week, family) = (meter("short"), meter("week"), meter("family"));
    let mut a = SyncedState::new();
    a.record_account(mark(10, 500, BlockKind::Rate));
    a.record_meter(&short, mark(20, 300, BlockKind::Rate));
    a.record_meter(&week, end(40));
    a.set_toggle(Toggle { on: false, order: 3 });
    let mut b = SyncedState::new();
    b.record_account(end(10));
    b.record_meter(&short, mark(20, 300, BlockKind::Usage));
    b.record_meter(&week, mark(40, 900, BlockKind::Usage));
    b.record_meter(&family, mark(5, 50, BlockKind::Usage));
    b.set_toggle(Toggle { on: true, order: 3 });
    let mut c = SyncedState::new();
    c.record_account(mark(10, 400, BlockKind::Usage));
    c.record_meter(&short, mark(20, 250, BlockKind::Usage));
    c.record_meter(&family, end(6));
    c.set_toggle(Toggle { on: true, order: 2 });
    [a, b, c]
}

#[test]
fn copies_merged_in_any_order_agree_and_merging_again_changes_nothing() {
    let copies = copies();
    let orders = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
    let merged: Vec<SyncedState> = orders
        .iter()
        .map(|order| {
            let mut state = copies[order[0]].clone();
            state.merge(&copies[order[1]]);
            state.merge(&copies[order[2]]);
            state
        })
        .collect();
    assert!(merged.windows(2).all(|w| w[0] == w[1]), "merge order changed the result: {merged:#?}");
    let mut again = merged[0].clone();
    for copy in &copies {
        assert!(!again.merge(copy), "merging a copy that is already in changed the state");
    }
    assert!(!again.merge(&merged[1]));
    // The tie rules: a mark beats an end with the same stamp, a later `until` beats an earlier
    // one, usage beats rate, and off beats on with the same edit position.
    assert!(!again.enabled());
    let short = meter("short");
    let limit = again.limit(std::slice::from_ref(&short), t(0)).unwrap();
    assert_eq!(limit.until, t(500));
    assert!(matches!(again.account_record(), Some(LimitRecord::Mark { .. })));
}

#[test]
fn an_early_reset_seen_on_one_device_ends_the_mark_on_both_after_sync() {
    let week = meter("week");
    let meters = [week.clone()];
    // Both devices hold the mark with the announced reset at 1000.
    let mut a = SyncedState::new();
    a.record_meter(&week, mark(100, 1000, BlockKind::Usage));
    let mut b = a.clone();
    // Device A reads the window refilled at 400, well before the announced time.
    assert!(a.record_meter(&week, end(400)));
    assert_eq!(a.limit(&meters, t(500)), None);
    // B still holds the announced time until it syncs; A receiving B's copy keeps the end.
    assert!(b.limit(&meters, t(500)).is_some());
    assert!(!a.merge(&b));
    assert!(b.merge(&a));
    assert_eq!(a.limit(&meters, t(500)), None);
    assert_eq!(b.limit(&meters, t(500)), None);
}

#[test]
fn a_reading_older_than_the_mark_does_not_end_it() {
    let short = meter("short");
    let meters = [short.clone()];
    let mut state = SyncedState::new();
    state.record_meter(&short, mark(200, 900, BlockKind::Rate));
    // An end from a reading taken before the mark was set, delivered late.
    assert!(!state.record_meter(&short, end(150)));
    // An end from the same server second as the mark is not later than it either.
    assert!(!state.record_meter(&short, end(200)));
    assert!(state.limit(&meters, t(300)).is_some());
    // A later reading ends it.
    assert!(state.record_meter(&short, end(201)));
    assert_eq!(state.limit(&meters, t(300)), None);
}

#[test]
fn the_limit_for_a_call_is_the_latest_of_the_account_mark_and_its_own_meters() {
    let (short, week, family) = (meter("short"), meter("week"), meter("family"));
    let mut state = SyncedState::new();
    state.record_meter(&short, mark(10, 200, BlockKind::Rate));
    state.record_meter(&family, mark(10, 5000, BlockKind::Usage));
    // A call that does not draw on the family meter is not held by it.
    let other_model = [short.clone(), week.clone()];
    let limit = state.limit(&other_model, t(100)).unwrap();
    assert!(limit.until < t(5000));
    assert_eq!(limit.kind, BlockKind::Rate);
    let family_model = [short.clone(), week.clone(), family.clone()];
    assert!(state.limit(&family_model, t(100)).unwrap().until > limit.until);
    // An account mark later than the meter's own mark holds the call longer, and its kind shows.
    state.record_account(mark(20, 900, BlockKind::Usage));
    let held = state.limit(&other_model, t(100)).unwrap();
    assert!(held.until > limit.until);
    assert_eq!(held.kind, BlockKind::Usage);
    // Once every mark that applies has passed, the call is not limited, while the family meter
    // still is.
    assert_eq!(state.limit(&other_model, t(900)), None);
    assert!(state.limit(&family_model, t(900)).is_some());
}

#[test]
fn a_pruned_mark_stays_ended_when_an_older_copy_arrives() {
    let short = meter("short");
    let meters = [short.clone()];
    // Another device set a longer mark earlier; this device's newer reading set a shorter one.
    let mut older = SyncedState::new();
    older.record_meter(&short, mark(100, 2000, BlockKind::Usage));
    let mut state = SyncedState::new();
    state.record_meter(&short, mark(300, 600, BlockKind::Usage));
    assert!(state.prune(t(700)));
    assert!(matches!(state.meter_records().next(), Some((_, LimitRecord::Expired { .. }))));
    assert!(!state.prune(t(700)));
    assert!(!state.merge(&older));
    assert_eq!(state.limit(&meters, t(800)), None);
    // A mark from the same reading on another device that ends later is still in effect.
    let mut same_reading = SyncedState::new();
    same_reading.record_meter(&short, mark(300, 1500, BlockKind::Usage));
    assert!(state.merge(&same_reading));
    assert!(state.limit(&meters, t(800)).is_some());
}

#[test]
fn a_pruned_mark_does_not_come_back_from_a_copy_that_still_holds_it() {
    let short = meter("short");
    let meters = [short.clone()];
    let mut peer = SyncedState::new();
    peer.record_account(mark(100, 600, BlockKind::Rate));
    peer.record_meter(&short, mark(300, 700, BlockKind::Usage));
    let mut state = peer.clone();
    assert!(state.prune(t(700)));
    let pruned = state.clone();
    assert!(!state.merge(&peer), "a mark that was already pruned changed the state");
    assert_eq!(state, pruned);
    // The peer takes the pruned records once, and both copies then agree.
    assert!(peer.merge(&state));
    assert_eq!(peer, state);
    assert!(!peer.merge(&state));
    // A limit from a newer reading still takes effect, for the meter and for the account.
    let mut newer = SyncedState::new();
    newer.record_meter(&short, mark(701, 900, BlockKind::Rate));
    assert!(state.merge(&newer));
    assert_eq!(state.limit(&meters, t(800)).unwrap().until, t(900));
    assert!(state.record_account(mark(702, 1000, BlockKind::Usage)));
    assert_eq!(state.limit(&meters, t(800)).unwrap().until, t(1000));
}

#[test]
fn copies_pruned_before_or_after_a_merge_agree_whatever_the_merge_order() {
    // Every record that two stamps, two end times and both kinds give, on the account and on a
    // meter, each also as pruned between the two end times.
    let (short, now) = (meter("short"), t(600));
    let mut records = Vec::new();
    for stamp in [100, 200] {
        records.push(end(stamp));
        for until in [500, 900] {
            records.extend([BlockKind::Rate, BlockKind::Usage].map(|kind| mark(stamp, until, kind)));
        }
    }
    let copy = |record: LimitRecord| {
        let mut state = SyncedState::new();
        state.record_account(record);
        state.record_meter(&short, record);
        state
    };
    let pruned = |state: &SyncedState| {
        let mut state = state.clone();
        state.prune(now);
        state
    };
    let merged = |a: &SyncedState, b: &SyncedState| {
        let mut state = a.clone();
        let changed = state.merge(b);
        assert_eq!(changed, state != *a, "merging {b:?} into {a:?} misreported a change");
        state
    };
    let plain: Vec<SyncedState> = records.iter().map(|record| copy(*record)).collect();
    let copies: Vec<SyncedState> = plain.iter().cloned().chain(plain.iter().map(pruned)).collect();
    for a in &copies {
        assert_eq!(merged(a, a), *a);
        // A copy that is pruned holds everything the copy held before.
        assert_eq!(merged(&pruned(a), a), pruned(a));
        for b in &copies {
            let ab = merged(a, b);
            assert_eq!(ab, merged(b, a));
            assert_eq!(merged(&ab, b), ab);
            assert_eq!(pruned(&ab), pruned(&merged(&pruned(a), b)), "pruning {a:?} before merging {b:?} changed the result");
            for c in &copies {
                assert_eq!(merged(&ab, c), merged(a, &merged(b, c)));
            }
        }
    }
}

#[test]
fn the_later_switch_edit_wins_whichever_copy_merges_first() {
    let mut a = SyncedState::new();
    let mut b = SyncedState::new();
    assert!(a.set_toggle(Toggle { on: false, order: 4 }));
    assert!(b.set_toggle(Toggle { on: true, order: 7 }));
    let a_copy = a.clone();
    a.merge(&b);
    b.merge(&a_copy);
    assert!(a.enabled() && b.enabled());
    // An older edit that arrives late does not apply.
    assert!(!a.set_toggle(Toggle { on: false, order: 5 }));
    assert!(a.enabled());
}

#[test]
fn an_account_is_usable_only_when_on_signed_in_here_and_not_limited() {
    let short = meter("short");
    let meters = [short.clone()];
    let mut account = AccountState::default();
    assert!(!account.usable(&meters, t(0)), "an account this device never signed in to is usable");
    account.device.session_received();
    assert!(account.usable(&meters, t(0)));

    account.device.renewal_refused();
    assert!(!account.usable(&meters, t(0)));
    // A sign-in on another device whose session reaches this one clears "reconnect needed".
    account.device.session_received();
    assert!(account.usable(&meters, t(0)));

    account.synced.set_toggle(Toggle { on: false, order: 1 });
    assert!(!account.usable(&meters, t(0)));
    account.synced.set_toggle(Toggle { on: true, order: 2 });

    account.synced.record_meter(&short, mark(0, 60, BlockKind::Rate));
    assert!(!account.usable(&meters, t(30)));
    assert!(account.usable(&meters, t(60)));

    account.device.given_at(t(10));
    account.device.renewal_refused();
    account.device.signed_out();
    assert!(!account.device.signed_in() && !account.device.reauth_required());
    assert_eq!(account.device.last_given(), None);
    assert!(!account.usable(&meters, t(100)));
}
