//! Terminal grid throughput and allocation check.

use std::alloc::System;
use std::hint::black_box;
use std::time::Instant;

use craft_term_grid::{Grid, GridError, TerminalModel};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn feed(grid: &mut impl TerminalModel, output: &str) {
    for c in output.chars() {
        match c {
            '\r' => grid.carriage_return(),
            '\n' => grid.line_feed(),
            '\x08' => grid.backspace(),
            '\t' => grid.tab(),
            _ => grid.print(c),
        }
    }
}

fn main() -> Result<(), GridError> {
    let quick = std::env::args().any(|arg| arg == "--quick");
    let bytes: usize = (if quick { 1 } else { 4 }) << 20;
    let passes: u32 = if quick { 4 } else { 16 };
    let cases = [
        ("short lines", "notes updated with the new workspace settings\r\n"),
        ("wrapping text", "plain words occupy cells and continue on another row "),
        ("wide text", "こんにちは terminal 你好 あいうえお\r\n"),
        ("tabs and backspaces", "one\tsecond\x08s\tthree\r\n"),
    ];
    let mut allocated = false;
    for (label, text) in cases {
        let output = text.repeat(bytes.div_ceil(text.len()));
        let mut grid = Grid::new(120, 50, 2000)?;
        let region = Region::new(GLOBAL);
        feed(&mut grid, &output);
        let start = Instant::now();
        for _ in 0..passes {
            feed(&mut grid, black_box(&output));
            black_box(&grid);
        }
        let elapsed = start.elapsed().as_secs_f64();
        let change = region.change();
        let allocations = change.allocations + change.reallocations;
        let rate = output.len() as f64 * f64::from(passes) / (1 << 20) as f64 / elapsed;
        println!("{label:>20}: {rate:7.1} MiB/s ({allocations} allocations)");
        allocated |= allocations != 0;
    }
    let mut grid = Grid::new(120, 50, 2000)?;
    let bursts = if quick { 20_000 } else { 200_000 };
    grid.clear_row_damage();
    let region = Region::new(GLOBAL);
    let start = Instant::now();
    for _ in 0..bursts {
        feed(&mut grid, black_box("\rnotes updated"));
        black_box(grid.changed_rows().sum::<usize>());
        grid.clear_row_damage();
    }
    let nanos = start.elapsed().as_secs_f64() * 1e9 / f64::from(bursts);
    let change = region.change();
    let allocations = change.allocations + change.reallocations;
    println!("{:>20}: {nanos:7.1} ns each ({allocations} allocations)", "sparse row bursts");
    allocated |= allocations != 0;

    if allocated {
        eprintln!("craft-term-grid allocated while updating cells");
        std::process::exit(1);
    }
    Ok(())
}
