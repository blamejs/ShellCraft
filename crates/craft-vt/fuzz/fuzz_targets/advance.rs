#![no_main]

use craft_vt::rendition::Rendition;
use craft_vt::{Parser, SgrParams, Sink};
use libfuzzer_sys::fuzz_target;

/// Fails on a printed control character: a C0 control, DEL or a C1 control.
#[derive(Default)]
struct NoControls(Rendition);

impl Sink for NoControls {
    fn print(&mut self, c: char) {
        assert!(!matches!(c, '\0'..='\x1f' | '\x7f'..='\u{9f}'), "printed {c:?}");
    }
    fn carriage_return(&mut self) {}
    fn line_feed(&mut self) {}
    fn backspace(&mut self) {}
    fn tab(&mut self) {}
    fn graphic_rendition(&mut self, params: SgrParams<'_>) {
        self.0.apply(params);
    }
}

fuzz_target!(|data: &[u8]| {
    // The first byte picks where the rest is split between two reads.
    let Some((&at, rest)) = data.split_first() else { return };
    let (head, tail) = rest.split_at(usize::from(at).min(rest.len()));
    let mut parser = Parser::new();
    let mut split = NoControls::default();
    parser.advance(&mut split, head);
    parser.advance(&mut split, tail);
    let mut whole = NoControls::default();
    Parser::new().advance(&mut whole, rest);
    assert_eq!(split.0, whole.0);

    // Reach color-operand handling even when the raw input has no complete SGR sequence.
    let prefixes: &[&[u8]] = &[b"\x1b[38;2;", b"\x1b[48;5;", b"\x1b[58:2:"];
    let alphabet = b"0123456789;:";
    let mut parser = Parser::new();
    parser.advance(&mut split, prefixes[usize::from(at) % prefixes.len()]);
    for &byte in rest.iter().take(64) {
        let parameter = alphabet[usize::from(byte) % alphabet.len()];
        parser.advance(&mut split, &[parameter]);
    }
    parser.advance(&mut split, b"m");
    std::hint::black_box(split.0);
});
