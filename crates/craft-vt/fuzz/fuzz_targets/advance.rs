#![no_main]

use craft_vt::{Parser, Sink};
use libfuzzer_sys::fuzz_target;

/// Fails on a printed control character: a C0 control, DEL or a C1 control.
struct NoControls;

impl Sink for NoControls {
    fn print(&mut self, c: char) {
        assert!(!matches!(c, '\0'..='\x1f' | '\x7f'..='\u{9f}'), "printed {c:?}");
    }
    fn carriage_return(&mut self) {}
    fn line_feed(&mut self) {}
    fn backspace(&mut self) {}
    fn tab(&mut self) {}
}

fuzz_target!(|data: &[u8]| {
    // The first byte picks where the rest is split between two reads.
    let Some((&at, rest)) = data.split_first() else { return };
    let (head, tail) = rest.split_at(usize::from(at).min(rest.len()));
    let mut parser = Parser::new();
    parser.advance(&mut NoControls, head);
    parser.advance(&mut NoControls, tail);
});
