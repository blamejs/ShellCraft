//! Sequence preflight and commit, without frame decoding or rendering.

use std::alloc::System;
use std::hint::black_box;
use std::process::ExitCode;
use std::time::Instant;

use shellcraft_proto::{FrameDisposition, ScreenFrame, ScreenSequence};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn main() -> ExitCode {
    let frames: u32 = if std::env::args().any(|arg| arg == "--quick") { 1 << 20 } else { 1 << 24 };
    let mut receiver = ScreenSequence::new();
    if receiver.commit(ScreenFrame::Keyframe { sequence: 0 }) != FrameDisposition::Apply {
        return ExitCode::FAILURE;
    }
    let region = Region::new(GLOBAL);
    let start = Instant::now();
    for frame in 1..=frames {
        let stamp = black_box(ScreenFrame::Delta { sequence: u64::from(frame), base: u64::from(frame - 1) });
        let _ = black_box(receiver.commit(stamp));
    }
    let elapsed = start.elapsed();
    let change = region.change();
    let allocations = change.allocations + change.reallocations;
    println!("Screen sequence: {:.2} ns/frame ({allocations} allocations)", elapsed.as_secs_f64() * 1e9 / f64::from(frames));
    if allocations == 0 && receiver.applied() == Some(u64::from(frames)) { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
