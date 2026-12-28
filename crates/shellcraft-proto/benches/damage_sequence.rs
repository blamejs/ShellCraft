//! Terminal frame decoding and screen sequence preflight without rendering.

use std::alloc::System;
use std::hint::black_box;
use std::process::ExitCode;
use std::time::Instant;

use shellcraft_proto::wire::{Frame, FrameHeader, FrameKind, HEADER_BYTES};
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
    if allocations != 0 || receiver.applied() != Some(u64::from(frames)) || !decode_frames(frames) {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn decode_frames(frames: u32) -> bool {
    let Ok(header) = FrameHeader::new(FrameKind::Delta, 1, 8) else { return false };
    let body = [b'x'; 8];
    let mut wire = [0; HEADER_BYTES + 8];
    wire[..HEADER_BYTES].copy_from_slice(&header.encode());
    wire[HEADER_BYTES..].copy_from_slice(&body);
    let expected = Some((Frame { header, payload: &body }, [].as_slice()));
    if Frame::decode_prefix(&wire) != Ok(expected) {
        return false;
    }

    let region = Region::new(GLOBAL);
    let start = Instant::now();
    for _ in 0..frames {
        let _ = black_box(Frame::decode_prefix(black_box(&wire)));
    }
    let elapsed = start.elapsed();
    let change = region.change();
    let allocations = change.allocations + change.reallocations;
    println!("Session frame decode: {:.2} ns/frame ({allocations} allocations)", elapsed.as_secs_f64() * 1e9 / f64::from(frames));
    allocations == 0
}
