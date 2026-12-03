# craft-vt

The escape-sequence front end of a terminal emulator, on [`vte`](https://crates.io/crates/vte)
0.15. A `Parser` reads the bytes a program writes to a terminal and calls a `Sink` for each action
it finds. It has no I/O, no `unsafe`, and builds for `wasm32-unknown-unknown`.

## What it reports

| Input | `Sink` method |
|-------|---------------|
| a printable character | `print` |
| CR (0x0D) | `carriage_return` |
| LF (0x0A) | `line_feed` |
| BS (0x08) | `backspace` |
| HT (0x09) | `tab` |

The parser reads Select Graphic Rendition (`CSI ... m`) and every other escape sequence and
control string to its end and reports nothing for it. It also drops the other C0 and C1 controls
and DEL (0x7F). Bytes that are not valid UTF-8 print U+FFFD. A character or a sequence may be split
between two calls to `Parser::advance`.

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

## Threads and cost

A `Parser` belongs to one stream and is owned by the thread that reads it. It is `Send` and holds
no lock. `Parser::advance` does not allocate: the crate builds `vte` without its `std` feature, so
an OSC string is kept in a fixed 1,024-byte buffer and its later bytes are dropped. A crate that
turns on `vte`'s `std` feature in the same build replaces that buffer with one that grows.

`cargo bench -p craft-vt` prints the throughput for plain text, text with SGR sequences, UTF-8
text and control-heavy input.

## Tests

`tests/it` covers the actions, splits at every byte, and a hostile-input sweep on `craft-testkit`
(`CRAFT_HOSTILE_DIVISOR` runs a fraction of it). `fuzz/` holds a `cargo fuzz` target,
`cargo +nightly fuzz run advance`, run from this folder.

## License

MIT OR Apache-2.0.
