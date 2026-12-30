//! The escape-sequence front end of a terminal emulator, on [`vte`].
//!
//! [`Parser`] reads the bytes a program writes to a terminal and calls a [`Sink`] for each action
//! it finds. The parser reports printable text, six C0 controls, graphic rendition, cursor and
//! erase commands, and terminal queries:
//!
//! | Input | [`Sink`] method |
//! |-------|-----------------|
//! | a printable character | [`Sink::print`] |
//! | CR (0x0D) | [`Sink::carriage_return`] |
//! | LF (0x0A), VT (0x0B) and FF (0x0C) | [`Sink::line_feed`] |
//! | BS (0x08) | [`Sink::backspace`] |
//! | HT (0x09) | [`Sink::tab`] |
//! | unqualified Select Graphic Rendition (CSI ... m) | [`Sink::graphic_rendition`] |
//! | supported cursor, erase, edit, scroll, tab, screen-switch, alignment, and reset actions | [`Sink::screen_control`] |
//!
//! The parser also reports primary device attributes, device status, cursor position, and
//! background color queries in stream order. It reads other escape sequences and control strings
//! to their ends and drops the other C0 controls, DEL (0x7F) and the C1 controls, whether written as
//! UTF-8 or as a single byte from 0x80 to 0x9F. Other bytes that are not valid UTF-8 print U+FFFD.
//! The parser keeps its state between calls to [`Parser::advance`], so a character or a sequence
//! may be split between reads. At the end of the output stream, [`Parser::finish`] emits U+FFFD
//! for an incomplete printable character and discards incomplete controls.
//!
//! The control functions are those of the xterm control-sequence reference
//! (<https://invisible-island.net/xterm/ctlseqs/ctlseqs.html>), and the parser states follow the
//! DEC parser description (<https://vt100.net/emu/dec_ansi_parser>), which `vte` implements.
//!
//! # Threads and cost
//!
//! A [`Parser`] belongs to one stream and is owned by the thread that reads it; it is `Send` and
//! holds no lock. [`Parser::advance`] does not allocate, which `tests/alloc.rs` checks with a
//! counting allocator. The crate builds `vte` without its `std` feature, and `vte` then keeps an OSC
//! string in a fixed 1,024-byte buffer. If another crate in the same build turns that feature on,
//! the buffer grows and the allocation test fails. The cost per byte is that of `vte`'s state
//! machine, a range check per character and control, and one call to the [`Sink`] per action.
//! [`Parser::advance`] is generic over the [`Sink`]. `benches/parse.rs` measures the throughput
//! against `vte` alone.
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

pub mod paste;
pub mod rendition;

use std::fmt;

use vte::Perform;

pub mod keys;

mod screen;

pub use screen::{CursorMove, EraseRange, ScreenControl, ScreenSwitch, TabControl};

/// The actions a [`Parser`] reports.
pub trait Sink {
    /// A printable character, in the order it was written.
    fn print(&mut self, c: char);

    /// A normalized REP count. The consumer resolves graphic eligibility and viewport limits.
    fn repeat_graphic(&mut self, _count: u16) {}

    /// CR (0x0D).
    fn carriage_return(&mut self);

    /// LF (0x0A), VT (0x0B) or FF (0x0C).
    fn line_feed(&mut self);

    /// BS (0x08).
    fn backspace(&mut self);

    /// HT (0x09).
    fn tab(&mut self);

    /// A complete Select Graphic Rendition sequence without a private prefix or intermediate bytes.
    ///
    /// Implement this to update the rendition of subsequent text. The default leaves it unchanged.
    fn graphic_rendition(&mut self, _params: SgrParams<'_>) {}

    /// A supported screen action, delivered in stream order.
    fn screen_control(&mut self, _control: ScreenControl) {}

    /// A complete terminal query in stream order. The host owns the reply and its transport.
    fn query(&mut self, _query: Query) {}
}

/// An application request for information about its terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Query {
    /// Primary device attributes (CSI c, CSI 0 c, or ESC Z).
    PrimaryDeviceAttributes,
    /// Terminal status (CSI 5 n).
    DeviceStatus,
    /// Cursor position (CSI 6 n).
    CursorPosition,
    /// DEC extended cursor position (CSI ? 6 n).
    ExtendedCursorPosition,
    /// Default background color (OSC 11 ; ? with BEL or ST).
    BackgroundColor(OscTerminator),
}

/// The delimiter that ended an Operating System Command (OSC).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OscTerminator {
    /// BEL (0x07).
    Bell,
    /// String Terminator (ESC followed by backslash).
    StringTerminator,
}

/// The numeric parameter groups of an SGR sequence, borrowed for the duration of the callback.
#[derive(Clone, Copy, Debug)]
pub struct SgrParams<'a>(&'a vte::Params);

impl<'a> SgrParams<'a> {
    /// Semicolons start new groups. Colons separate subparameters within a group.
    ///
    /// Omitted values are zero, including the default reset in `CSI m`. Values larger than
    /// `u16::MAX` saturate. The parser assigns no color or attribute meanings to the values.
    pub fn groups(self) -> impl Iterator<Item = &'a [u16]> {
        self.0.iter()
    }
}

/// The parser for one stream of terminal output.
#[derive(Default)]
pub struct Parser {
    vt: vte::Parser,
    /// The continuation bytes still missing from a UTF-8 character that the last read may have
    /// ended inside of, or 0.
    missing: usize,
    pending_osc_end: bool,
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
        let mut actions = Actions { sink, pending_osc_end: &mut self.pending_osc_end };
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
        // Plain text and most CSI-heavy output contain no complete or split string terminator.
        // BEL reports its query synchronously in the regular parser.
        if bytes.contains(&0x1B) && (bytes.last() == Some(&0x1B) || bytes.contains(&b'\\')) {
            advance_with_string_terminators(&mut self.vt, &mut actions, bytes);
        } else {
            actions.complete_osc_end(bytes[0]);
            self.vt.advance(&mut actions, bytes);
            *actions.pending_osc_end = false;
        }
        self.missing = match missing(bytes) {
            0 if need > bytes.len() && bytes.iter().all(|&b| is_continuation(b)) => need - bytes.len(),
            n => n,
        };
    }

    /// Ends the output stream. A partial printable UTF-8 character prints U+FFFD.
    ///
    /// Incomplete control sequences are discarded. The parser returns to the ground state.
    pub fn finish<S: Sink>(&mut self, sink: &mut S) {
        // NUL forces vte to resolve any ground-state UTF-8 prefix without ending a string.
        // Only a printable replacement may leave this EOF probe.
        self.vt.advance(&mut EndOfStream(sink), b"\0");
        *self = Self::new();
    }
}

struct EndOfStream<'s, S>(&'s mut S);

impl<S: Sink> Perform for EndOfStream<'_, S> {
    fn print(&mut self, c: char) {
        if c == '\u{fffd}' {
            self.0.print(c);
        }
    }
}

#[cold]
fn advance_with_string_terminators<S: Sink>(vt: &mut vte::Parser, actions: &mut Actions<'_, S>, mut bytes: &[u8]) {
    while let Some(&next) = bytes.first() {
        actions.complete_osc_end(next);
        let count = vt.advance_until_terminated(actions, bytes);
        let (processed, rest) = bytes.split_at(count);
        // vte reports a non-BEL OSC for both ESC and cancellation. Only ESC followed by
        // backslash is a string terminator, including when the two bytes arrive separately.
        *actions.pending_osc_end &= processed.last() == Some(&0x1B);
        bytes = rest;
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
/// (other escape sequences and device control strings)
/// drop what they are given.
struct Actions<'s, S> {
    sink: &'s mut S,
    pending_osc_end: &'s mut bool,
}

impl<S: Sink> Actions<'_, S> {
    fn complete_osc_end(&mut self, next: u8) {
        if std::mem::take(self.pending_osc_end) && next == b'\\' {
            self.sink.query(Query::BackgroundColor(OscTerminator::StringTerminator));
        }
    }
}

impl<S: Sink> Actions<'_, S> {
    // Keep the larger cursor/erase decoder outside vte's streamed parser loop.
    #[cold]
    #[inline(never)]
    fn screen_action(&mut self, params: &vte::Params, intermediates: &[u8], action: char) {
        match intermediates {
            [] if action == 'b' => {
                if let Some(count) = screen::repeat_count(params) {
                    self.sink.repeat_graphic(count);
                }
            }
            [] => {
                if let Some(control) = screen::decode(params, action) {
                    self.sink.screen_control(control);
                }
            }
            [b'?'] if matches!(action, 'h' | 'l') => {
                for control in params.iter().filter_map(|group| screen::decode_private(group, action == 'h')) {
                    self.sink.screen_control(control);
                }
            }
            [b'?'] if action == 'W' && params.iter().eq([[5].as_slice()]) => self.sink.screen_control(ScreenControl::Tabs(TabControl::Reset)),
            [b'!'] if action == 'p' && (params.is_empty() || params.iter().eq([[0].as_slice()])) => {
                self.sink.screen_control(ScreenControl::SoftReset);
            }
            _ => {}
        }
    }
}

impl<S: Sink> Perform for Actions<'_, S> {
    #[inline(always)]
    fn print(&mut self, c: char) {
        // vte can report DEL and a C1 split across reads as printed characters.
        if !matches!(c, '\x7f'..='\u{9f}') {
            self.sink.print(c);
        }
    }

    #[inline(always)]
    fn execute(&mut self, byte: u8) {
        match byte {
            b'\r' => self.sink.carriage_return(),
            // The xterm reference treats VT and FF as LF.
            b'\n' | 0x0B | 0x0C => self.sink.line_feed(),
            0x08 => self.sink.backspace(),
            b'\t' => self.sink.tab(),
            _ => {}
        }
    }

    #[inline]
    fn csi_dispatch(&mut self, params: &vte::Params, intermediates: &[u8], ignore: bool, action: char) {
        if action == 'm' && !ignore && intermediates.is_empty() {
            self.sink.graphic_rendition(SgrParams(params));
            return;
        }
        if !matches!(action, 'c' | 'n') || ignore {
            if !ignore {
                self.screen_action(params, intermediates, action);
            }
            return;
        }
        let mut groups = params.iter();
        let query = match (action, intermediates, groups.next(), groups.next()) {
            ('c', [], None | Some([0]), None) => Query::PrimaryDeviceAttributes,
            ('n', [], Some([5]), None) => Query::DeviceStatus,
            ('n', [], Some([6]), None) => Query::CursorPosition,
            ('n', [b'?'], Some([6]), None) => Query::ExtendedCursorPosition,
            _ => return,
        };
        self.sink.query(query);
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        if !ignore && intermediates.is_empty() {
            match byte {
                b'D' => self.sink.line_feed(),
                b'E' => {
                    self.sink.carriage_return();
                    self.sink.line_feed();
                }
                b'H' => self.sink.screen_control(ScreenControl::Tabs(TabControl::SetStop)),
                b'M' => self.sink.screen_control(ScreenControl::ReverseIndex),
                b'7' => self.sink.screen_control(ScreenControl::SaveCursor),
                b'8' => self.sink.screen_control(ScreenControl::RestoreCursor),
                b'Z' => self.sink.query(Query::PrimaryDeviceAttributes),
                b'c' => self.sink.screen_control(ScreenControl::HardReset),
                _ => {}
            }
        } else if !ignore && intermediates == b"#" && byte == b'8' {
            self.sink.screen_control(ScreenControl::ScreenAlignment);
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
        if params == [b"11".as_slice(), b"?".as_slice()] {
            if bell_terminated {
                self.sink.query(Query::BackgroundColor(OscTerminator::Bell));
            } else {
                *self.pending_osc_end = true;
            }
        }
    }

    #[inline]
    fn terminated(&self) -> bool {
        *self.pending_osc_end
    }
}
