//! Legacy PC-style cursor key encoding.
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
    let modifier_bits = u8::from(modifiers.shift) | (u8::from(modifiers.alt) << 1) | (u8::from(modifiers.control) << 2);
    if modifier_bits != 0 {
        return CursorSequence(Bytes::Modified([0x1B, b'[', b'1', b';', b'1' + modifier_bits, final_byte]));
    }
    let prefix = match mode {
        CursorKeyMode::Normal => b'[',
        CursorKeyMode::Application => b'O',
    };
    CursorSequence(Bytes::Plain([0x1B, prefix, final_byte]))
}
