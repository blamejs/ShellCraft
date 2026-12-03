//! Time per call of `order`, printed as nanoseconds.
//!
//! Run with `cargo bench -p craft-accounts`. The binding holds 64 accounts, and in the last two
//! lines 1024, with 4 meters each. Every eighth account is off, every eighth is limited on the
//! call's meter, and the others were given conversations at different times, so each mode sorts a
//! full list.

use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::Instant;

use craft_accounts::{AccountId, AccountState, Binding, BlockKind, LimitRecord, MeterId, Timestamp, Toggle, order};

const ROUNDS: u32 = 200_000;

fn report(name: &str, rounds: u32, start: Instant) {
    let nanos = start.elapsed().as_nanos() / u128::from(rounds);
    println!("{name:<40} {nanos:>6} ns");
}

/// `count` accounts with their states, set up as the module comment describes.
fn accounts(count: usize, meters: &[MeterId]) -> (Vec<AccountId>, BTreeMap<AccountId, AccountState>) {
    let list: Vec<AccountId> = (0..count).filter_map(|i| AccountId::new(&format!("account-{i:04}")).ok()).collect();
    let mut states = BTreeMap::new();
    let modulus = i64::try_from(count).unwrap_or(1);
    for (i, account) in list.iter().enumerate() {
        let n = i64::try_from(i).unwrap_or(0);
        let mut state = AccountState::default();
        state.device.session_received();
        // Given in an order unlike list order.
        state.device.given_at(Timestamp::from_unix_millis((n * 37) % modulus));
        for meter in meters {
            state.synced.record_meter(
                meter,
                LimitRecord::Mark { stamp: Timestamp::from_unix_millis(10), until: Timestamp::from_unix_millis(20), kind: BlockKind::Rate },
            );
        }
        match i % 8 {
            1 => {
                state.synced.set_toggle(Toggle { on: false, order: 1 });
            }
            2 => {
                state.synced.record_meter(
                    &meters[1],
                    LimitRecord::Mark {
                        stamp: Timestamp::from_unix_millis(100),
                        until: Timestamp::from_unix_millis(100_000 - n),
                        kind: BlockKind::Usage,
                    },
                );
            }
            _ => {}
        }
        states.insert(account.clone(), state);
    }
    (list, states)
}

fn main() {
    let meters: Vec<MeterId> = ["short", "week", "family", "other"].iter().filter_map(|m| MeterId::new(m).ok()).collect();
    let call = [meters[0].clone(), meters[1].clone()];
    let now = Timestamp::from_unix_millis(1_000);

    let (list, states) = accounts(64, &meters);
    let sticky = list.get(40);
    for (name, binding) in [
        ("order, ordered, 64 accounts", Binding::Ordered(&list)),
        ("order, balanced, 64 accounts", Binding::Balanced(&list)),
        ("order, single", Binding::Single(&list)),
    ] {
        let start = Instant::now();
        for _ in 0..ROUNDS {
            black_box(order(black_box(binding), sticky, black_box(&call), now, |a| states.get(a)).ok());
        }
        report(name, ROUNDS, start);
    }

    // The caller's lookup, which each of the calls above makes once per account.
    let start = Instant::now();
    for _ in 0..ROUNDS {
        for account in black_box(&list) {
            black_box(states.get(account));
        }
    }
    report("state lookups alone, 64 accounts", ROUNDS, start);

    // Sixteen times the accounts, to show how the time grows with the list.
    let (list, states) = accounts(1024, &meters);
    let rounds = ROUNDS / 16;
    let start = Instant::now();
    for _ in 0..rounds {
        black_box(order(black_box(Binding::Ordered(&list)), list.get(640), black_box(&call), now, |a| states.get(a)).ok());
    }
    report("order, ordered, 1024 accounts", rounds, start);
    let start = Instant::now();
    for _ in 0..rounds {
        for account in black_box(&list) {
            black_box(states.get(account));
        }
    }
    report("state lookups alone, 1024 accounts", rounds, start);
}
