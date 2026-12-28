//! Parser throughput: `cargo bench -p craft-vt`.
//!
//! Each case parses 4 MiB of generated terminal output 16 times, after one untimed pass, and prints
//! the rate in MiB/s: through `craft_vt::Parser` into a sink that counts the actions, and through
//! `vte::Parser` alone into a performer that counts the same calls. A counting global allocator
//! counts the allocations of `craft_vt::Parser`'s passes, the untimed one included, and the bench
//! exits with an error when the count is above zero.

use std::alloc::System;
use std::hint::black_box;
use std::process::ExitCode;
use std::time::Instant;

use craft_vt::keys::{CursorKey, CursorKeyMode, CursorModifiers, encode_cursor_key};
use craft_vt::{Parser, Sink};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

/// The size of one generated input.
const SIZE: usize = 4 << 20;

/// The timed passes per case.
const PASSES: u32 = 16;

#[derive(Default)]
struct Count {
    chars: u64,
    controls: u64,
}

impl Sink for Count {
    fn print(&mut self, _: char) {
        self.chars += 1;
    }
    fn carriage_return(&mut self) {
        self.controls += 1;
    }
    fn line_feed(&mut self) {
        self.controls += 1;
    }
    fn backspace(&mut self) {
        self.controls += 1;
    }
    fn tab(&mut self) {
        self.controls += 1;
    }
}

impl vte::Perform for Count {
    fn print(&mut self, _: char) {
        self.chars += 1;
    }
    fn execute(&mut self, _: u8) {
        self.controls += 1;
    }
}

/// `unit` repeated to at least [`SIZE`] bytes.
fn repeat(unit: &[u8]) -> Vec<u8> {
    unit.repeat(SIZE.div_ceil(unit.len().max(1)))
}

/// MiB/s for [`PASSES`] passes of `parse` over `input`, after one untimed pass.
fn rate(input: &[u8], mut parse: impl FnMut(&[u8])) -> f64 {
    parse(input);
    let start = Instant::now();
    for _ in 0..PASSES {
        parse(black_box(input));
    }
    let seconds = start.elapsed().as_secs_f64();
    (input.len() as f64 * f64::from(PASSES)) / f64::from(1u32 << 20) / seconds
}

fn main() -> ExitCode {
    let mut allocated = false;
    let cases: [(&str, Vec<u8>); 4] = [
        ("ascii lines", repeat(b"drwxr-xr-x  12 user  staff   384 Nov 21 23:41 target and some more text here\r\n")),
        ("sgr every word", repeat(b"\x1b[1;34mbin\x1b[0m \x1b[38;5;208mlib\x1b[0m \x1b[38;2;10;200;30msrc\x1b[0m\r\n")),
        ("utf-8 text", repeat("\u{65e5}\u{672c}\u{8a9e}\u{306e}\u{30c6}\u{30ad}\u{30b9}\u{30c8} caf\u{e9} \u{2192}\r\n".as_bytes())),
        ("controls", repeat(b"a\tb\x08c\rd\n")),
    ];
    for (name, input) in &cases {
        let mut parser = Parser::new();
        let mut sink = Count::default();
        let region = Region::new(GLOBAL);
        let ours = rate(input, |bytes| parser.advance(&mut sink, bytes));
        let change = region.change();
        let allocations = change.allocations + change.reallocations;
        allocated |= allocations > 0;
        let mut vt = vte::Parser::new();
        let mut performer = Count::default();
        let plain = rate(input, |bytes| vt.advance(&mut performer, bytes));
        let (sink, performer) = black_box((sink, performer));
        println!(
            "{name:>16}: craft-vt {ours:6.0} MiB/s, vte alone {plain:6.0} MiB/s ({} chars, {} controls; vte {} chars, {} controls; craft-vt {allocations} allocations)",
            sink.chars, sink.controls, performer.chars, performer.controls
        );
    }
    allocated |= bench_cursor_keys();
    if allocated {
        eprintln!("craft-vt allocated while parsing or encoding");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn bench_cursor_keys() -> bool {
    const EVENTS: u32 = 1 << 20;
    let cases = [
        ("normal cursor", CursorKey::Up, CursorKeyMode::Normal, CursorModifiers::default()),
        ("application cursor", CursorKey::Home, CursorKeyMode::Application, CursorModifiers::default()),
        ("modified cursor", CursorKey::End, CursorKeyMode::Application, CursorModifiers { shift: true, alt: false, control: true }),
    ];
    let mut allocated = false;
    for (name, key, mode, modifiers) in cases {
        let region = Region::new(GLOBAL);
        let start = Instant::now();
        for _ in 0..EVENTS {
            let (key, mode, modifiers) = black_box((key, mode, modifiers));
            let encoded = encode_cursor_key(key, mode, modifiers);
            black_box(encoded.as_bytes());
        }
        let elapsed = start.elapsed().as_secs_f64();
        let change = region.change();
        let allocations = change.allocations + change.reallocations;
        allocated |= allocations > 0;
        let ns_per_event = elapsed * 1e9 / f64::from(EVENTS);
        println!("{name:>18}: {ns_per_event:6.2} ns/event ({allocations} allocations)");
    }
    allocated
}
