//! Legacy PC-style cursor, editing, and function key encoding.
//!
//! The normal and application sequences and the modifier parameter follow the
//! [xterm control sequence reference](https://invisible-island.net/xterm/ctlseqs/ctlseqs.html).

/// A cursor key in an xterm-compatible layout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CursorKey {
    Up,
    Down,
    Right,
    Left,
    Home,
    End,
}

/// The cursor key mode requested by the application running in the terminal.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CursorKeyMode {
    #[default]
    Normal,
    Application,
}

/// Resolved PC-style modifiers. The caller applies platform and profile key policies first.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CursorModifiers {
    pub shift: bool,
    pub alt: bool,
    pub control: bool,
}

impl CursorModifiers {
    fn parameter(self) -> u8 {
        let bits = u8::from(self.shift) | (u8::from(self.alt) << 1) | (u8::from(self.control) << 2);
        b'1' + bits
    }
}

/// An owned, allocation-free sequence ready to write to the terminal's input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CursorSequence(Bytes);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Bytes {
    Plain([u8; 3]),
    Modified([u8; 6]),
}

impl CursorSequence {
    /// The sequence to write, in 7-bit escape form.
    pub fn as_bytes(&self) -> &[u8] {
        match &self.0 {
            Bytes::Plain(bytes) => bytes,
            Bytes::Modified(bytes) => bytes,
        }
    }
}

/// Encode an arrow, Home or End for an xterm-compatible application.
///
/// Unmodified keys respect cursor key mode. Modified keys use CSI with a single
/// modifier parameter in either mode. This encoder does not read terminfo or
/// choose bindings for physical keys.
pub fn encode_cursor_key(key: CursorKey, mode: CursorKeyMode, modifiers: CursorModifiers) -> CursorSequence {
    let final_byte = match key {
        CursorKey::Up => b'A',
        CursorKey::Down => b'B',
        CursorKey::Right => b'C',
        CursorKey::Left => b'D',
        CursorKey::Home => b'H',
        CursorKey::End => b'F',
    };
    let modifier = modifiers.parameter();
    if modifier != b'1' {
        return CursorSequence(Bytes::Modified([0x1B, b'[', b'1', b';', modifier, final_byte]));
    }
    let prefix = match mode {
        CursorKeyMode::Normal => b'[',
        CursorKeyMode::Application => b'O',
    };
    CursorSequence(Bytes::Plain([0x1B, prefix, final_byte]))
}

/// An editing or function key in an xterm-compatible layout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LegacyKey {
    Insert,
    Delete,
    PageUp,
    PageDown,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
}

/// An owned, allocation-free editing or function key sequence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LegacySequence {
    bytes: [u8; 7],
    len: usize,
}

impl LegacySequence {
    /// The sequence to write, in 7-bit escape form.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// Encodes resolved editing and function keys for a legacy xterm session.
///
/// The caller chooses which physical keys and modifiers the terminal receives.
/// These keys have the same encoding in normal and application cursor mode.
pub fn encode_legacy_key(key: LegacyKey, modifiers: CursorModifiers) -> LegacySequence {
    let modifier = modifiers.parameter();
    let parameter: &[u8] = match key {
        LegacyKey::F1 => return encode_function_letter(b'P', modifier),
        LegacyKey::F2 => return encode_function_letter(b'Q', modifier),
        LegacyKey::F3 => return encode_function_letter(b'R', modifier),
        LegacyKey::F4 => return encode_function_letter(b'S', modifier),
        LegacyKey::Insert => b"2",
        LegacyKey::Delete => b"3",
        LegacyKey::PageUp => b"5",
        LegacyKey::PageDown => b"6",
        LegacyKey::F5 => b"15",
        LegacyKey::F6 => b"17",
        LegacyKey::F7 => b"18",
        LegacyKey::F8 => b"19",
        LegacyKey::F9 => b"20",
        LegacyKey::F10 => b"21",
        LegacyKey::F11 => b"23",
        LegacyKey::F12 => b"24",
    };
    let mut bytes = [0; 7];
    bytes[..2].copy_from_slice(b"\x1b[");
    let mut end = 2 + parameter.len();
    bytes[2..end].copy_from_slice(parameter);
    if modifier != b'1' {
        bytes[end..end + 2].copy_from_slice(&[b';', modifier]);
        end += 2;
    }
    bytes[end] = b'~';
    LegacySequence { bytes, len: end + 1 }
}

fn encode_function_letter(final_byte: u8, modifier: u8) -> LegacySequence {
    if modifier == b'1' {
        LegacySequence { bytes: [0x1B, b'O', final_byte, 0, 0, 0, 0], len: 3 }
    } else {
        LegacySequence { bytes: [0x1B, b'[', b'1', b';', modifier, final_byte, 0], len: 6 }
    }
}
