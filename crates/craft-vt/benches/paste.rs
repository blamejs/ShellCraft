use std::alloc::System;
use std::env;
use std::hint::black_box;
use std::time::Instant;

use craft_vt::paste::{PasteEncoder, PasteMode};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn encode(text: &str, mode: PasteMode) {
    let mut encoder = PasteEncoder::new(black_box(text), mode);
    let mut buffer = [0; 1024];
    loop {
        let progress = encoder.fill(&mut buffer);
        black_box(&buffer[..progress.written]);
        if progress.finished {
            break;
        }
    }
}

fn main() {
    let iterations = if env::args_os().any(|arg| arg == "--quick") { 15 } else { 150 };
    let plain = "let value = 12 + 34;    ".repeat(65_536);
    let mixed = "let value = 12 + 34;\r\n\tprint(\"é\");\n".repeat(32_768);
    for (name, text, mode) in [("plain", plain.as_str(), PasteMode::Plain), ("bracketed with line endings", mixed.as_str(), PasteMode::Bracketed)] {
        encode(text, mode);
        let bytes = text.len() as f64 * f64::from(iterations);
        let start = Instant::now();
        let region = Region::new(GLOBAL);
        for _ in 0..iterations {
            encode(text, mode);
        }
        let elapsed = start.elapsed().as_secs_f64();
        let allocation = region.change();
        println!(
            "{name}: {:.1} MiB/s; {} allocations, {} reallocations",
            bytes / (1024.0 * 1024.0) / elapsed,
            allocation.allocations,
            allocation.reallocations
        );
    }
}
