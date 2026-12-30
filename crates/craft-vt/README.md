# craft-vt

The escape-sequence front end of a terminal emulator, on [`vte`](https://crates.io/crates/vte)
0.15. A `Parser` reads the bytes a program writes to a terminal and calls a `Sink` for each action
it finds. It has no I/O, no `unsafe`, and builds for `wasm32-unknown-unknown`.

## What it reports

| Input | `Sink` method |
|-------|---------------|
| a printable character | `print` |
| CR (0x0D) | `carriage_return` |
| LF (0x0A), VT (0x0B) and FF (0x0C) | `line_feed` |
| BS (0x08) | `backspace` |
| HT (0x09) | `tab` |
| unqualified Select Graphic Rendition (CSI ... m) | `graphic_rendition` |
| supported cursor, erase, edit, scroll, tab, screen-switch, alignment, and reset actions | `screen_control` |
| repeat preceding graphic (REP, CSI Ps b) | `repeat_graphic` |
| device attributes, terminal status, standard and extended cursor position, and default background color requests | `query` |

REP reports a count of one when the parameter is omitted or zero. The sink owns the remembered
graphic and the limit on rendered repeats.

The SGR callback borrows ordered numeric groups. Semicolons separate groups, colons separate
subparameters in a group, and omitted values are zero. Sinks can leave the callback at its
default to ignore rendition changes. A sink that tracks text attributes can call
`rendition::Rendition::apply` with the same groups. It retains palette indices for the active theme
and exact RGB values for foreground, background, and underline color. Attribute resets and color
changes apply in order without allocating.

Screen actions deliver a `ScreenControl` in stream order. Queries deliver a `Query` in that same
order, including the BEL or ST terminator on an OSC 11 background color request. The caller decides
whether to send a reply and owns its transport. Unsupported escape sequences and control strings
produce no corresponding action. The parser drops the other C0 controls, DEL (0x7F), and C1 controls
in either UTF-8 or single-byte form.

A character or escape sequence can span calls to `Parser::advance`. Invalid UTF-8 prints U+FFFD.
Call `Parser::finish` at the end of the output stream to emit U+FFFD for an incomplete printable
UTF-8 character, discard incomplete control sequences, and reset the parser for a new stream.

The control functions are those of the xterm control-sequence reference
(<https://invisible-island.net/xterm/ctlseqs/ctlseqs.html>), and the parser states follow the DEC
parser description (<https://vt100.net/emu/dec_ansi_parser>).

## Use

```rust
use craft_vt::{Parser, Sink};

struct Screen;

impl Sink for Screen {
    fn print(&mut self, c: char) { /* draw c at the cursor */ }
    fn carriage_return(&mut self) {}
    fn line_feed(&mut self) {}
    fn backspace(&mut self) {}
    fn tab(&mut self) {}
}

let mut parser = Parser::new();
parser.advance(&mut Screen, b"\x1b[1mbold\x1b[0m\r\n");
```

## Input encoding

`keys::encode_cursor_key` returns the bytes for an arrow, Home, or End in an
xterm-compatible terminal. Ordinary keys use the requested normal or application
cursor mode. Shift, Alt, and Control combine into a single modifier parameter.
`keys::encode_legacy_key` handles Insert, Delete, Page Up, Page Down, and F1 through F12.
These keys use the same encoding in normal and application cursor mode.
The caller resolves the platform key and profile binding before encoding.

`paste::PasteEncoder` writes one plain or bracketed paste into caller-owned buffers. It converts LF
and CRLF to CR and filters C0 controls other than tab, form feed, and CR. In bracketed mode it wraps
retained text in one pair of markers. Each step reports bytes written and whether the paste is complete.
A step can discard input without writing bytes, and output chunks can split UTF-8 or a marker. Retain
any bytes that the input transport has yet to accept before requesting the next chunk.

## Threads and cost

A `Parser` belongs to one stream and is owned by the thread that reads it. It is `Send` and holds
no lock. `Parser::advance` does not allocate. The crate builds `vte` without its `std` feature,
and `vte` then keeps an OSC string in a fixed 1,024-byte buffer. A crate that turns on `vte`'s
`std` feature in the same build replaces that buffer with one that grows, and `tests/alloc.rs`
then fails.

`cargo bench -p craft-vt` prints the throughput of `craft-vt` and of `vte` alone for plain text,
text with SGR sequences, UTF-8 text and control-heavy input, and the allocations `craft-vt` made.
It exits with an error when that count is above zero.

Cursor key encoding does not allocate or perform I/O. The same benchmark measures
the cost of encoding ordinary and modified keys.

## Tests

`tests/it` covers the actions, splits at every byte, and a hostile-input sweep on `craft-testkit`
(`CRAFT_HOSTILE_DIVISOR` runs a fraction of it). `tests/alloc.rs` counts the allocations of a
parse with a counting global allocator and fails on any. `fuzz/` holds a `cargo fuzz` target,
`cargo +nightly fuzz run advance`, run from this folder.

## License

MIT OR Apache-2.0.
