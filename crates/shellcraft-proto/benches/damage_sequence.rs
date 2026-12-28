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
    #[cfg(feature = "local-session")]
    if !decode_screen_parts(frames / 32) {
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

#[cfg(feature = "local-session")]
fn decode_screen_parts(frames: u32) -> bool {
    use shellcraft_proto::session::{ScreenCell, ScreenSize};
    use shellcraft_proto::wire::screen::{PART_HEADER_BYTES, PartHeader, ScreenPart, encode_cell};

    const COLUMNS: u16 = 120;
    let metadata = PartHeader { base: 0, size: ScreenSize { columns: COLUMNS, rows: 1 }, cursor: (0, 1), index: 0, parts: 1, first_row: 0, rows: 1 };
    let mut payload = [0; PART_HEADER_BYTES + 1 + COLUMNS as usize * 4];
    payload[..PART_HEADER_BYTES].copy_from_slice(&metadata.encode());
    for cell in payload[PART_HEADER_BYTES + 1..].as_chunks_mut::<4>().0 {
        *cell = encode_cell(ScreenCell::Single('x'));
    }
    let Ok(header) = FrameHeader::new(FrameKind::Keyframe, 1, payload.len()) else { return false };
    let frame = Frame { header, payload: &payload };
    if ScreenPart::decode(frame).is_err() {
        return false;
    }
    let region = Region::new(GLOBAL);
    let start = Instant::now();
    for _ in 0..frames {
        let _ = black_box(ScreenPart::decode(black_box(frame)));
    }
    let elapsed = start.elapsed();
    let change = region.change();
    let allocations = change.allocations + change.reallocations;
    let cells = f64::from(frames) * f64::from(COLUMNS);
    println!("Screen part decode: {:.2} ns/cell ({allocations} allocations)", elapsed.as_secs_f64() * 1e9 / cells);
    allocations == 0
}
