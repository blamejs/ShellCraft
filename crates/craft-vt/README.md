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

The SGR callback borrows ordered numeric groups. Semicolons separate groups, colons separate
subparameters in a group, and omitted values are zero. Sinks can leave the callback at its
default to ignore rendition changes. A sink that tracks text attributes can call
`rendition::Rendition::apply` with the same groups. It retains palette indices for the active theme
and exact RGB values for foreground, background, and underline color. Attribute resets and color
changes apply in order without allocating.

Other escape sequences and control strings are consumed
without an escape-sequence callback. This version does not report OSC strings.
It also drops the other C0 controls, DEL (0x7F) and the C1 controls, whether written as UTF-8 or
as a single byte from 0x80 to 0x9F. Other bytes that are not valid UTF-8 print U+FFFD. A character
or a sequence may be split between two calls to `Parser::advance`.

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

## Cursor keys

`keys::encode_cursor_key` returns the bytes for an arrow, Home, or End in an
xterm-compatible terminal. Ordinary keys use the requested normal or application
cursor mode. Shift, Alt, and Control combine into a single modifier parameter.
The caller resolves the platform key and profile binding before encoding.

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
