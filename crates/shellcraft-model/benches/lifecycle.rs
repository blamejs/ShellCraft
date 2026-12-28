use std::alloc::System;
use std::env;
use std::hint::black_box;
use std::time::Instant;

use shellcraft_model::{SessionEnd, SessionEvent, SessionId, SessionLifecycle};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use uuid::Uuid;

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn run(iterations: u32) {
    let id = SessionId::from_uuid(Uuid::nil());
    let events = [
        SessionEvent::HostStarted,
        SessionEvent::RecoveryStarted,
        SessionEvent::HostRecovered,
        SessionEvent::Ended(SessionEnd::ProcessExited { code: Some(0) }),
    ];

    for _ in 0..iterations {
        let mut session = SessionLifecycle::new(black_box(id));
        for event in events {
            black_box(session.apply(black_box(event)));
        }
        black_box(session);
    }
}

fn main() {
    let iterations = if env::args_os().any(|arg| arg == "--quick") { 100_000 } else { 2_000_000 };
    run(1_000);
    let start = Instant::now();
    let region = Region::new(GLOBAL);
    run(iterations);
    let allocation = region.change();

    println!(
        "{:.2} ns per session lifecycle, {} allocations, {} reallocations",
        start.elapsed().as_secs_f64() * 1e9 / f64::from(iterations),
        allocation.allocations,
        allocation.reallocations
    );
}
