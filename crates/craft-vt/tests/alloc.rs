//! `Parser::advance` does not allocate. A counting global allocator watches a new parser read mixed
//! output in 7-byte reads, an OSC string four times longer than `vte`'s fixed buffer among it. The
//! test runs without the test harness, so no other thread allocates while it counts.

use std::alloc::System;
use std::hint::black_box;
use std::process::ExitCode;

use craft_vt::keys::{CursorModifiers, LegacyKey, encode_legacy_key};
use craft_vt::rendition::{Color, Rendition};
use craft_vt::{Parser, Query, SgrParams, Sink};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

/// Counts the actions.
#[derive(Default)]
struct Count {
    actions: u64,
    rendition_groups: usize,
    rendition: Rendition,
    queries: usize,
}

impl Sink for Count {
    fn print(&mut self, _: char) {
        self.actions += 1;
    }
    fn carriage_return(&mut self) {
        self.actions += 1;
    }
    fn line_feed(&mut self) {
        self.actions += 1;
    }
    fn backspace(&mut self) {
        self.actions += 1;
    }
    fn tab(&mut self) {
        self.actions += 1;
    }
    fn graphic_rendition(&mut self, params: SgrParams<'_>) {
        self.rendition_groups += params.groups().count();
        self.rendition.apply(params);
    }
    fn query(&mut self, _: Query) {
        self.queries += 1;
    }
}

fn main() -> ExitCode {
    let mut input = b"$ ls\r\n\x1b[1;34mbin\x1b[0m\tdocs\x08 caf\xc3\xa9 \xe2\x86\x92 \xf0\x9f\xa6\xa6\x0c\xff\xc2\x85".to_vec();
    input.extend_from_slice(b"\x1b]0;");
    input.extend(std::iter::repeat_n(b'x', 4096));
    input.extend_from_slice(b"\x07\x1bPq#0;2;0;0;0\x1b\\\x1b[c\x1b[6n\x1b]11;?\x1b\\end\r\n\x1b[38:2::30:60:90;58;5;9m");
    let mut parser = Parser::new();
    let mut sink = Count::default();

    let region = Region::new(GLOBAL);
    for chunk in input.chunks(7) {
        parser.advance(&mut sink, chunk);
    }
    let modifiers = CursorModifiers { shift: true, alt: true, control: true };
    let shortcut = encode_legacy_key(black_box(LegacyKey::F12), black_box(modifiers));
    black_box(shortcut.as_bytes());
    let change = region.change();

    let allocations = change.allocations + change.reallocations;
    let expected = Rendition { foreground: Color::Rgb([30, 60, 90]), underline_color: Color::Indexed(9), ..Rendition::default() };
    if allocations > 0 || sink.actions == 0 || sink.rendition_groups == 0 || sink.queries != 3 || sink.rendition != expected {
        eprintln!(
            "craft-vt alloc: {allocations} allocations while parsing and encoding, {} actions, {} rendition groups, {} queries",
            sink.actions, sink.rendition_groups, sink.queries
        );
        return ExitCode::FAILURE;
    }
    println!(
        "craft-vt alloc: 0 allocations while parsing and encoding, {} actions, {} rendition groups, {} queries",
        sink.actions, sink.rendition_groups, sink.queries
    );
    ExitCode::SUCCESS
}
