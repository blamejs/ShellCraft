use std::alloc::System;
use std::hint::black_box;
use std::time::{Duration, Instant};

use craft_term_grid::{GridError, TerminalFeed, TerminalGrid};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn main() -> Result<(), GridError> {
    check_resized_alternate_reset()?;
    let passes = if std::env::args_os().any(|arg| arg == "--quick") { 4 } else { 32 };
    let sample = "\x1b[1;34mworkspace\x1b[0m\t café 進行\r\noutput updated\x08.\r\n";
    let input = sample.repeat((1_usize << 20).div_ceil(sample.len()));
    let unstyled = "workspace\t café 進行\r\noutput updated\x08.\r\n";
    let unstyled = unstyled.repeat((1_usize << 20).div_ceil(unstyled.len()));
    measure::<false>("parser to grid with unstyled output", passes, &unstyled, b"")?;
    measure::<true>("parser to grid", passes, &input, b"")?;
    measure::<true>("parser to grid within margins", passes, &input, b"\x1b[2;49r\x1b[49H")?;
    measure::<true>("parser to alternate grid", passes, &input, b"\x1b[?1049h")?;
    measure::<false>("parser and alternate-screen switches", passes, &"\x1b[?1049hpage\x1b[?1049l".repeat(512), b"")?;
    measure::<false>(
        "parser and terminal edits",
        passes,
        &"\x1b[3@progress\x1b[2P\x1b[7X\x1b[2L\x1b[2M\x1b[2S\x1b[2T".repeat(512),
        b"\x1b[2;49r\x1b[4H",
    )?;
    measure::<false>("parser and programmable tabs", passes, &"\r\t\t\x1b[2Zitem\r\n".repeat(1024), b"\x1b[3g\x1b[6G\x1bH\x1b[101G\x1bH\r")?;
    measure::<false>("parser overwriting the right margin", passes, &"output ".repeat(1 << 17), b"\x1b[?7l")?;
    measure_repeat_in_partial_region(passes)
}

fn check_resized_alternate_reset() -> Result<(), GridError> {
    for alternate_active in [false, true] {
        let mut grid = TerminalGrid::<true>::new(5, 3, 8)?;
        let mut feed = TerminalFeed::new();
        feed.advance(&mut grid, "\x1b[?47h\x1b[44m\x1b[2K\x1b[mabcd文".as_bytes());
        if !alternate_active {
            feed.advance(&mut grid, b"\x1b[?47l");
        }
        let mut grid = grid.resized(6, 3)?;
        if !alternate_active {
            feed.advance(&mut grid, b"\x1b[?47h");
        }

        let region = Region::new(GLOBAL);
        feed.advance(&mut grid, b"\x1bc");
        let change = region.change();
        assert_eq!(change.allocations + change.reallocations, 0, "alternate hard reset allocated after resize");
    }
    Ok(())
}

fn measure_repeat_in_partial_region(passes: i32) -> Result<(), GridError> {
    let mut source = TerminalGrid::<true>::new(3, 5, 4_096)?;
    let mut feed = TerminalFeed::new();
    // At width three the second glyph wraps over blue padding. At width four
    // both glyphs fit on one row and the padding style becomes a wrap anchor.
    let wrapped_line = "\x1b[44m\x1b[2K\x1b[m文文".as_bytes();
    for _ in 0..2_048 {
        feed.advance(&mut source, wrapped_line);
        feed.advance(&mut source, b"\r\n");
    }
    // Leave space at the right edge of the region's bottom row and keep an
    // anchored row below the region.
    feed.advance(&mut source, "文\r\n".as_bytes());
    feed.advance(&mut source, wrapped_line);
    feed.advance(&mut source, b"\r");

    let mut elapsed = Duration::ZERO;
    let mut allocations = 0;
    for _ in 0..passes {
        let mut grid = source.resized(4, 5)?;
        feed.advance(&mut grid, b"\x1b[2;4r\x1b[4;4H");
        grid.clear_row_damage();

        // On an identically prepared grid, literal "文文文" takes the same two wraps.
        let region = Region::new(GLOBAL);
        let start = Instant::now();
        feed.advance(&mut grid, black_box(b"\x1b[3b"));
        elapsed += start.elapsed();
        let change = region.change();
        allocations += change.allocations + change.reallocations;
        black_box(&grid);
    }
    let nanos = elapsed.as_secs_f64() * 1e9 / f64::from(passes);
    println!("parser REP within margins after reflow: {nanos:.1} ns/op ({allocations} allocations)");
    assert_eq!(allocations, 0, "terminal feed allocated during partial-region REP");
    Ok(())
}

fn measure<const RENDITION: bool>(label: &str, passes: i32, input: &str, setup: &[u8]) -> Result<(), GridError> {
    let mut grid = TerminalGrid::<RENDITION>::new(120, 50, 2_000)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, setup);
    let region = Region::new(GLOBAL);
    for burst in input.as_bytes().chunks(64 * 1024) {
        feed.advance(&mut grid, burst);
    }
    let start = Instant::now();
    for _ in 0..passes {
        for burst in black_box(input.as_bytes()).chunks(64 * 1024) {
            feed.advance(&mut grid, burst);
        }
        black_box(&grid);
    }
    let elapsed = start.elapsed().as_secs_f64();
    let change = region.change();
    let allocations = change.allocations + change.reallocations;
    let rate = input.len() as f64 * f64::from(passes) / (1_usize << 20) as f64 / elapsed;
    println!("{label}: {rate:.1} MiB/s ({allocations} allocations)");
    if allocations != 0 {
        eprintln!("terminal feed allocated while applying output");
        std::process::exit(1);
    }
    Ok(())
}
