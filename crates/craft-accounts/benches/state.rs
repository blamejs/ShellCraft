//! Time per operation of the state functions, printed as nanoseconds.
//!
//! Run with `cargo bench -p craft-accounts`. Each operation runs on an account with 16 meters, all
//! marked, and the call draws on 3 of them.

use std::hint::black_box;
use std::time::Instant;

use craft_accounts::{BlockKind, LimitRecord, MeterId, SyncedState, Timestamp, Toggle};

const METERS: usize = 16;
const ROUNDS: u32 = 1_000_000;

fn state(meters: &[MeterId], stamp: i64) -> SyncedState {
    let mut state = SyncedState::new();
    for (i, meter) in meters.iter().enumerate() {
        let i = i64::try_from(i).unwrap_or(0);
        state.record_meter(
            meter,
            LimitRecord::Mark {
                stamp: Timestamp::from_unix_millis(stamp + i),
                until: Timestamp::from_unix_millis(10_000 + i),
                kind: BlockKind::Usage,
            },
        );
    }
    state.record_account(LimitRecord::Mark {
        stamp: Timestamp::from_unix_millis(stamp),
        until: Timestamp::from_unix_millis(5_000),
        kind: BlockKind::Rate,
    });
    state.set_toggle(Toggle { on: true, order: u64::try_from(stamp).unwrap_or(0) });
    state
}

fn report(name: &str, start: Instant) {
    let nanos = start.elapsed().as_nanos() / u128::from(ROUNDS);
    println!("{name:<40} {nanos:>6} ns");
}

fn main() {
    let meters: Vec<MeterId> = (0..METERS).filter_map(|i| MeterId::new(&format!("meter-{i:02}")).ok()).collect();
    let call = [meters[1].clone(), meters[7].clone(), meters[14].clone()];
    let a = state(&meters, 100);
    let b = state(&meters, 200);
    let now = Timestamp::from_unix_millis(1_000);

    let start = Instant::now();
    for _ in 0..ROUNDS {
        black_box(black_box(&a).limit(black_box(&call), now));
    }
    report("limit, 3 of 16 meters", start);

    let start = Instant::now();
    let mut target = a.clone();
    for i in 0..ROUNDS {
        let stamp = Timestamp::from_unix_millis(300 + i64::from(i));
        black_box(target.record_meter(&meters[7], LimitRecord::End { stamp }));
    }
    report("record_meter, existing meter", start);

    let start = Instant::now();
    for _ in 0..ROUNDS {
        let mut target = black_box(&a).clone();
        black_box(target.merge(black_box(&b)));
    }
    report("clone and merge, 16 meters", start);

    let start = Instant::now();
    for _ in 0..ROUNDS {
        black_box(black_box(&a).clone());
    }
    report("clone alone, 16 meters", start);
}
