use std::collections::BTreeMap;

use craft_accounts::{AccountId, AccountState, Binding, BlockKind, LimitRecord, MeterId, Timestamp, Toggle, Unavailable, order};

/// A clock that moves only when the test moves it.
struct Clock {
    now: Timestamp,
}

impl Clock {
    fn new() -> Self {
        Self { now: Timestamp::from_unix_millis(1_000_000) }
    }

    fn advance(&mut self, secs: i64) {
        self.now = Timestamp::from_unix_millis(self.now.unix_millis() + secs * 1000);
    }

    /// The time `secs` seconds from now.
    fn after(&self, secs: i64) -> Timestamp {
        Timestamp::from_unix_millis(self.now.unix_millis() + secs * 1000)
    }
}

fn id(i: usize) -> AccountId {
    AccountId::new(&format!("account-{i:02}")).unwrap()
}

fn meter(name: &str) -> MeterId {
    MeterId::new(name).unwrap()
}

fn signed_in() -> AccountState {
    let mut state = AccountState::default();
    state.device.session_received();
    state
}

/// `count` accounts, all on and signed in on this device, with their list.
fn accounts(count: usize) -> (Vec<AccountId>, BTreeMap<AccountId, AccountState>) {
    let list: Vec<AccountId> = (0..count).map(id).collect();
    let states = list.iter().map(|a| (a.clone(), signed_in())).collect();
    (list, states)
}

/// Marks `meter` of `account` limited until `until`.
fn limit(states: &mut BTreeMap<AccountId, AccountState>, account: &AccountId, meter: &MeterId, now: Timestamp, until: Timestamp) {
    let state = states.get_mut(account).unwrap();
    state.synced.record_meter(meter, LimitRecord::Mark { stamp: now, until, kind: BlockKind::Usage });
}

fn ids(order: &craft_accounts::Order<'_>) -> Vec<AccountId> {
    order.iter().map(|p| p.account.clone()).collect()
}

#[test]
fn ordered_tries_the_sticky_account_then_list_order_then_the_soonest_reset() {
    let mut clock = Clock::new();
    let week = meter("week");
    let meters = [week.clone()];
    let (list, mut states) = accounts(5);
    // Account 1 resets in an hour, account 3 in ten minutes.
    limit(&mut states, &list[1], &week, clock.now, clock.after(3600));
    limit(&mut states, &list[3], &week, clock.now, clock.after(600));

    let result = order(Binding::Ordered(&list), Some(&list[4]), &meters, clock.now, |a| states.get(a)).unwrap();
    assert_eq!(ids(&result), [&list[4], &list[0], &list[2], &list[3], &list[1]].map(Clone::clone));
    assert_eq!(result.first_available(), Some(&list[4]));
    assert!(result.iter().take(3).all(|p| p.limit.is_none()));
    assert!(result.iter().skip(3).all(|p| p.limit.is_some()));

    // A limited sticky account is not put first: it waits with the other limited accounts.
    let result = order(Binding::Ordered(&list), Some(&list[1]), &meters, clock.now, |a| states.get(a)).unwrap();
    assert_eq!(result.first().map(|p| p.account), Some(&list[0]));

    // Once account 3's reset passes, it is back ahead of the later accounts in list order.
    clock.advance(600);
    let result = order(Binding::Ordered(&list), None, &meters, clock.now, |a| states.get(a)).unwrap();
    assert_eq!(ids(&result), [&list[0], &list[2], &list[3], &list[4], &list[1]].map(Clone::clone));
}

#[test]
fn a_limit_on_another_meter_does_not_move_the_account() {
    let clock = Clock::new();
    let (week, family) = (meter("week"), meter("family"));
    let (list, mut states) = accounts(3);
    limit(&mut states, &list[0], &family, clock.now, clock.after(600));

    let result = order(Binding::Ordered(&list), None, &[week], clock.now, |a| states.get(a)).unwrap();
    assert_eq!(result.first_available(), Some(&list[0]));
    let result = order(Binding::Ordered(&list), None, &[family], clock.now, |a| states.get(a)).unwrap();
    assert_eq!(result.first_available(), Some(&list[1]));
}

#[test]
fn balanced_gives_each_of_64_accounts_one_new_conversation_before_any_gets_a_second() {
    let mut clock = Clock::new();
    let meters = [meter("short")];
    let (list, mut states) = accounts(64);
    // Account 10 was given a conversation before the others were ever given one.
    states.get_mut(&list[10]).unwrap().device.given_at(clock.now);
    clock.advance(1);

    let mut given = Vec::new();
    for _ in 0..128 {
        let result = order(Binding::Balanced(&list), None, &meters, clock.now, |a| states.get(a)).unwrap();
        let account = result.first_available().unwrap().clone();
        states.get_mut(&account).unwrap().device.given_at(clock.now);
        given.push(account);
        clock.advance(1);
    }
    // The accounts never given come first, in list order, and account 10 after them.
    let first: Vec<AccountId> = list.iter().filter(|a| **a != list[10]).chain([&list[10]]).cloned().collect();
    assert_eq!(given[..64], first[..]);
    // The second round repeats the first.
    assert_eq!(given[64..], given[..64]);

    // The sticky account stays first however recently it was given.
    let result = order(Binding::Balanced(&list), Some(&given[127]), &meters, clock.now, |a| states.get(a)).unwrap();
    assert_eq!(result.first_available(), Some(&given[127]));
}

#[test]
fn balanced_puts_an_account_never_given_before_one_given_at_the_earliest_time() {
    let clock = Clock::new();
    let (list, mut states) = accounts(2);
    states.get_mut(&list[0]).unwrap().device.given_at(Timestamp::from_unix_millis(i64::MIN));
    let result = order(Binding::Balanced(&list), None, &[], clock.now, |a| states.get(a)).unwrap();
    assert_eq!(ids(&result), [&list[1], &list[0]].map(Clone::clone));
}

#[test]
fn of_64_accounts_only_those_on_and_signed_in_here_are_ordered_and_the_limited_follow_by_reset() {
    let clock = Clock::new();
    let week = meter("week");
    let meters = [week.clone()];
    let (list, mut states) = accounts(64);
    let mut left_out = Vec::new();
    for (i, account) in list.iter().enumerate() {
        let state = states.get_mut(account).unwrap();
        match i % 8 {
            1 => {
                state.synced.set_toggle(Toggle { on: false, order: 1 });
                left_out.push(account.clone());
            }
            2 => {
                state.device.renewal_refused();
                left_out.push(account.clone());
            }
            3 => {
                state.device.signed_out();
                left_out.push(account.clone());
            }
            4 | 5 => {
                // Resets in reverse list order, so list order and reset order differ.
                let secs = i64::try_from(1000 - i).unwrap();
                limit(&mut states, account, &week, clock.now, clock.after(secs));
            }
            _ => {}
        }
    }
    // An account in the list without state, as after its removal.
    let mut with_removed = list.clone();
    with_removed.insert(7, AccountId::new("removed").unwrap());

    for binding in [Binding::Ordered(&with_removed), Binding::Balanced(&with_removed)] {
        let result = order(binding, None, &meters, clock.now, |a| states.get(a)).unwrap();
        let ordered = ids(&result);
        assert_eq!(ordered.len(), 64 - left_out.len());
        assert!(ordered.iter().all(|a| !left_out.contains(a) && a.as_str() != "removed"));
        let picks: Vec<_> = result.iter().collect();
        let available = picks.iter().take_while(|p| p.limit.is_none()).count();
        assert!(picks[available..].iter().all(|p| p.limit.is_some()), "an available account follows a limited one");
        assert!(picks[available..].windows(2).all(|w| w[0].limit.unwrap().until <= w[1].limit.unwrap().until));
    }

    // With every account left out, there is nothing to try.
    for account in &list {
        states.get_mut(account).unwrap().synced.set_toggle(Toggle { on: false, order: 2 });
    }
    let result = order(Binding::Ordered(&list), None, &meters, clock.now, |a| states.get(a));
    assert_eq!(result, Err(Unavailable::NoAccount));
}

#[test]
fn an_account_listed_twice_is_tried_once_at_its_first_position() {
    let clock = Clock::new();
    let (list, states) = accounts(3);
    let repeated = [list[2].clone(), list[0].clone(), list[2].clone(), list[1].clone()];
    let result = order(Binding::Ordered(&repeated), None, &[], clock.now, |a| states.get(a)).unwrap();
    assert_eq!(ids(&result), [&list[2], &list[0], &list[1]].map(Clone::clone));

    // A sticky account listed twice is tried once, first.
    let result = order(Binding::Balanced(&repeated), Some(&list[2]), &[], clock.now, |a| states.get(a)).unwrap();
    assert_eq!(ids(&result), [&list[2], &list[0], &list[1]].map(Clone::clone));
}

#[test]
fn an_account_listed_twice_is_tried_once_when_each_lookup_returns_a_separate_copy() {
    let clock = Clock::new();
    let (list, states) = accounts(3);
    // The lookup returns the state from a different copy on each call, so the same account
    // comes back at a different address each time.
    let copies: Vec<BTreeMap<AccountId, AccountState>> = (0..8).map(|_| states.clone()).collect();
    let calls = std::cell::Cell::new(0);
    let lookup = |a: &AccountId| {
        let n = calls.get();
        calls.set(n + 1);
        copies[n % copies.len()].get(a)
    };
    let repeated = [list[1].clone(), list[0].clone(), list[1].clone(), list[2].clone(), list[0].clone()];
    for binding in [Binding::Ordered(&repeated), Binding::Balanced(&repeated)] {
        calls.set(0);
        let result = order(binding, None, &[], clock.now, lookup).unwrap();
        assert_eq!(ids(&result), [&list[1], &list[0], &list[2]].map(Clone::clone));
        assert_eq!(calls.get(), 3, "each distinct account is looked up once");
    }
}

#[test]
fn single_and_pinned_never_fall_back_to_another_account() {
    let mut clock = Clock::new();
    let week = meter("week");
    let meters = [week.clone()];
    let (list, mut states) = accounts(3);
    let pinned = list[1].clone();

    for binding in [Binding::Single(&list[..]), Binding::Pinned(&list[0])] {
        let result = order(binding, Some(&list[2]), &meters, clock.now, |a| states.get(a)).unwrap();
        assert_eq!(ids(&result), [list[0].clone()]);
    }
    let result = order(Binding::Pinned(&pinned), None, &meters, clock.now, |a| states.get(a)).unwrap();
    assert_eq!(ids(&result), std::slice::from_ref(&pinned));

    // A limited account is returned with its limit, and the others are not tried.
    limit(&mut states, &pinned, &week, clock.now, clock.after(60));
    let result = order(Binding::Pinned(&pinned), None, &meters, clock.now, |a| states.get(a)).unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result.first().and_then(|p| p.limit).map(|l| l.until), Some(clock.after(60)));
    assert_eq!(result.first_available(), None);
    clock.advance(60);
    let result = order(Binding::Pinned(&pinned), None, &meters, clock.now, |a| states.get(a)).unwrap();
    assert_eq!(result.first_available(), Some(&pinned));

    let reason = |states: &BTreeMap<AccountId, AccountState>| {
        let single = order(Binding::Single(std::slice::from_ref(&pinned)), None, &meters, clock.now, |a| states.get(a)).err();
        let pin = order(Binding::Pinned(&pinned), None, &meters, clock.now, |a| states.get(a)).err();
        assert_eq!(single, pin);
        single
    };
    states.get_mut(&pinned).unwrap().synced.set_toggle(Toggle { on: false, order: 1 });
    assert_eq!(reason(&states), Some(Unavailable::Off));
    states.get_mut(&pinned).unwrap().device.renewal_refused();
    assert_eq!(reason(&states), Some(Unavailable::ReconnectNeeded));
    states.get_mut(&pinned).unwrap().device.signed_out();
    assert_eq!(reason(&states), Some(Unavailable::SignedOut));
    states.remove(&pinned);
    assert_eq!(reason(&states), Some(Unavailable::Missing));
    let empty: [AccountId; 0] = [];
    assert_eq!(order(Binding::Single(&empty), None, &meters, clock.now, |a| states.get(a)), Err(Unavailable::NoAccount));
}
