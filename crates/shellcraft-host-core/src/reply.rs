use std::io::{Cursor, Write};

use craft_term_grid::{OscTerminator, TerminalQuery};
use shellcraft_proto::session::ScreenPosition;

/// Maximum size of a response, including its escape sequences.
pub(crate) const MAX_REPLY_BYTES: usize = b"\x1b]11;rgb:0000/0000/0000\x1b\\".len();

pub(crate) struct Reply {
    bytes: [u8; MAX_REPLY_BYTES],
    offset: usize,
    len: usize,
}

impl Reply {
    pub(crate) fn encode(query: TerminalQuery, cursor: ScreenPosition, background: [u8; 3]) -> Option<Self> {
        let mut bytes = [0; MAX_REPLY_BYTES];
        let mut out = Cursor::new(bytes.as_mut_slice());
        match query {
            // The plain-text grid does not yet implement a terminal device profile.
            TerminalQuery::PrimaryDeviceAttributes => return None,
            TerminalQuery::DeviceStatus => out.write_all(b"\x1b[0n"),
            TerminalQuery::CursorPosition | TerminalQuery::ExtendedCursorPosition => {
                let row = u16::try_from(cursor.row).ok()?.checked_add(1)?;
                let column = u16::try_from(cursor.column).ok()?.checked_add(1)?;
                let prefix = if query == TerminalQuery::ExtendedCursorPosition { "?" } else { "" };
                write!(out, "\x1b[{prefix}{row};{column}R")
            }
            TerminalQuery::BackgroundColor(terminator) => {
                let [red, green, blue] = background.map(|channel| u16::from(channel) * 257);
                let end = match terminator {
                    OscTerminator::Bell => "\x07",
                    OscTerminator::StringTerminator => "\x1b\\",
                };
                write!(out, "\x1b]11;rgb:{red:04x}/{green:04x}/{blue:04x}{end}")
            }
            _ => return None,
        }
        .ok()?;
        let len = usize::try_from(out.position()).ok()?;
        Some(Self { bytes, offset: 0, len })
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes[self.offset..self.len]
    }

    pub(crate) fn continuation(&self) -> bool {
        self.offset != 0
    }

    /// Advances this reply and returns whether it was completely written.
    pub(crate) fn consume(&mut self, written: usize) -> bool {
        self.offset += written;
        self.offset == self.len
    }
}
