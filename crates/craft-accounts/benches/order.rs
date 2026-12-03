//! Time per call of `order`, printed as nanoseconds.
//!
//! Run with `cargo bench -p craft-accounts`. The binding holds 64 accounts with 4 meters each.
//! Every eighth account is off, every eighth is limited on the call's meter, and the others were
//! given conversations at different times, so each mode sorts a full list.

use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::Instant;

use craft_accounts::{AccountId, AccountState, Binding, BlockKind, LimitRecord, MeterId, Timestamp, Toggle, order};

const ACCOUNTS: usize = 64;
const ROUNDS: u32 = 200_000;

fn report(name: &str, start: Instant) {
    let nanos = start.elapsed().as_nanos() / u128::from(ROUNDS);
    println!("{name:<40} {nanos:>6} ns");
}

fn main() {
    let meters: Vec<MeterId> = ["short", "week", "family", "other"].iter().filter_map(|m| MeterId::new(m).ok()).collect();
    let list: Vec<AccountId> = (0..ACCOUNTS).filter_map(|i| AccountId::new(&format!("account-{i:02}")).ok()).collect();
    let mut states = BTreeMap::new();
    for (i, account) in list.iter().enumerate() {
        let n = i64::try_from(i).unwrap_or(0);
        let mut state = AccountState::default();
        state.device.session_received();
        // Given in an order unlike list order.
        state.device.given_at(Timestamp::from_unix_millis((n * 37) % 64));
        for meter in &meters {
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
    let call = [meters[0].clone(), meters[1].clone()];
    let now = Timestamp::from_unix_millis(1_000);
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
        report(name, start);
    }

    // The caller's lookup, which each of the calls above makes once per account.
    let start = Instant::now();
    for _ in 0..ROUNDS {
        for account in black_box(&list) {
            black_box(states.get(account));
        }
    }
    report("state lookups alone, 64 accounts", start);
}
