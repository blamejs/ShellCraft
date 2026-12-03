//! The escape-sequence front end of a terminal emulator, on [`vte`].
//!
//! [`Parser`] reads the bytes a program writes to a terminal and calls a [`Sink`] for each action
//! it finds. This version passes on printable text and four C0 controls:
//!
//! | Input | [`Sink`] method |
//! |-------|-----------------|
//! | a printable character | [`Sink::print`] |
//! | CR (0x0D) | [`Sink::carriage_return`] |
//! | LF (0x0A) | [`Sink::line_feed`] |
//! | BS (0x08) | [`Sink::backspace`] |
//! | HT (0x09) | [`Sink::tab`] |
//!
//! The parser reads Select Graphic Rendition (`CSI ... m`) and every other escape sequence and
//! control string to its end and calls no [`Sink`] method for it. It also drops the other C0 and C1
//! controls and DEL (0x7F). Bytes that are not valid UTF-8 print U+FFFD. The parser keeps its state
//! between calls to [`Parser::advance`], so a character or a sequence may be split between reads.
//!
//! The control functions are those of the xterm control-sequence reference
//! (<https://invisible-island.net/xterm/ctlseqs/ctlseqs.html>), and the parser states follow the
//! DEC parser description (<https://vt100.net/emu/dec_ansi_parser>), which `vte` implements.
//!
//! # Threads and cost
//!
//! A [`Parser`] belongs to one stream and is owned by the thread that reads it; it is `Send` and
//! holds no lock. [`Parser::advance`] does not allocate: `vte` is built without its `std` feature,
//! so an OSC string is kept in a fixed 1,024-byte buffer and its later bytes are dropped. The cost
//! per byte is that of `vte`'s state machine and one call to the [`Sink`] per action, which the
//! compiler can inline because [`Parser::advance`] is generic over the [`Sink`].
//! `benches/parse.rs` measures the throughput.
//!
//! ```
//! use craft_vt::{Parser, Sink};
//!
//! #[derive(Default)]
//! struct Line(String);
//!
//! impl Sink for Line {
//!     fn print(&mut self, c: char) {
//!         self.0.push(c);
//!     }
//!     fn carriage_return(&mut self) {}
//!     fn line_feed(&mut self) {}
//!     fn backspace(&mut self) {
//!         self.0.pop();
//!     }
//!     fn tab(&mut self) {}
//! }
//!
//! let mut parser = Parser::new();
//! let mut line = Line::default();
//! parser.advance(&mut line, b"\x1b[1;31mred\x1b[0m");
//! parser.advance(&mut line, b"!x\x08");
//! assert_eq!(line.0, "red!");
//! ```

use std::fmt;

use vte::Perform;

/// The actions a [`Parser`] reports.
pub trait Sink {
    /// A printable character, in the order it was written.
    fn print(&mut self, c: char);

    /// CR (0x0D).
    fn carriage_return(&mut self);

    /// LF (0x0A).
    fn line_feed(&mut self);

    /// BS (0x08).
    fn backspace(&mut self);

    /// HT (0x09).
    fn tab(&mut self);
}

/// The parser for one stream of terminal output.
#[derive(Default)]
pub struct Parser {
    vt: vte::Parser,
    /// The continuation bytes still missing from a UTF-8 character that the last read may have
    /// ended inside of, or 0.
    missing: usize,
}

impl Parser {
    /// A parser in the ground state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses `bytes` and calls `sink` for each action they hold, in order. A character or
    /// sequence that `bytes` ends inside of is finished by the next call.
    pub fn advance<S: Sink>(&mut self, sink: &mut S, mut bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let mut actions = Actions { sink };
        // vte 0.15 finishes a character split between reads from the first four bytes of the next
        // read, and when those bytes also hold the characters after it, it skips them. The end of
        // the character therefore goes to vte on its own.
        let mut need = self.missing;
        if need > 0 && bytes.len() > need && bytes.iter().take(need).all(|&b| is_continuation(b)) {
            let (end, rest) = bytes.split_at(need);
            self.vt.advance(&mut actions, end);
            bytes = rest;
            need = 0;
        }
        self.vt.advance(&mut actions, bytes);
        self.missing = match missing(bytes) {
            0 if need > bytes.len() && bytes.iter().all(|&b| is_continuation(b)) => need - bytes.len(),
            n => n,
        };
    }
}

/// Whether `byte` continues a UTF-8 character.
fn is_continuation(byte: u8) -> bool {
    byte & 0xC0 == 0x80
}

/// The continuation bytes missing from the UTF-8 character that `bytes` ends inside of: the bytes
/// from the last lead byte on are fewer than that lead byte starts. 0 when `bytes` ends at a
/// character boundary or in bytes that are not UTF-8.
fn missing(bytes: &[u8]) -> usize {
    let Some(lead) = bytes.iter().rev().take(4).position(|&b| !is_continuation(b)) else {
        return 0;
    };
    let have = lead + 1;
    let len: usize = match bytes.get(bytes.len() - have) {
        Some(0xC2..=0xDF) => 2,
        Some(0xE0..=0xEF) => 3,
        Some(0xF0..=0xF4) => 4,
        _ => return 0,
    };
    len.saturating_sub(have)
}

impl fmt::Debug for Parser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Parser").finish_non_exhaustive()
    }
}

/// The `vte` callbacks that forward to a [`Sink`]. The callbacks it leaves at their defaults
/// (escape sequences, control sequences including SGR, OSC strings and device control strings)
/// drop what they are given.
struct Actions<'s, S> {
    sink: &'s mut S,
}

impl<S: Sink> Perform for Actions<'_, S> {
    fn print(&mut self, c: char) {
        // vte reports DEL, and a C1 control that a read ended inside of, as printed characters.
        if !matches!(c, '\x7f'..='\u{9f}') {
            self.sink.print(c);
        }
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\r' => self.sink.carriage_return(),
            b'\n' => self.sink.line_feed(),
            0x08 => self.sink.backspace(),
            b'\t' => self.sink.tab(),
            _ => {}
        }
    }
}
