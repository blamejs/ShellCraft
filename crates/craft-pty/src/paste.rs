//! Chunking of input written to a PTY in canonical mode.
//!
//! In canonical mode the terminal driver holds a line until it ends, and its line buffer is
//! small: [`CANON_LINE_MAX`] bytes. A paste written in one piece can fill it, and the driver then
//! drops input. [`chunk_len`] cuts the pending input into pieces of at most [`CANON_CHUNK`] bytes
//! that end at a line boundary where the input has one. A single line longer than the buffer
//! still loses its excess bytes in canonical mode, however it is written;
//! `PtyLoop` reports such a line in `Turn::line_overflow`.

/// The largest piece written in one write while the PTY is in canonical mode.
pub const CANON_CHUNK: usize = 512;

/// The longest line, its line feed included, that the terminal driver holds in canonical mode:
/// 4,096 bytes on Linux and Android, 1,024 (`MAX_CANON`) on macOS and the BSDs.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub const CANON_LINE_MAX: usize = 4096;

/// The longest line, its line feed included, that the terminal driver holds in canonical mode:
/// 4,096 bytes on Linux and Android, 1,024 (`MAX_CANON`) on macOS and the BSDs.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub const CANON_LINE_MAX: usize = 1024;

/// The length of the next piece of `pending` to write, at most `limit` bytes.
///
/// When `pending` fits in `limit`, the whole of it is the piece. Otherwise the piece ends just
/// after the last line feed or carriage return in the first `limit` bytes. When those bytes hold
/// no line boundary, the piece is `limit` bytes, shortened so it does not end inside a UTF-8
/// sequence. The result is never 0 while `pending` and `limit` are not empty.
///
/// It examines up to `limit` bytes of `pending` plus one byte of lookahead and does not allocate.
pub fn chunk_len(pending: &[u8], limit: usize) -> usize {
    if pending.len() <= limit {
        return pending.len();
    }
    if limit == 0 {
        return 0;
    }
    let window = &pending[..limit];
    if let Some(i) = memchr::memrchr2(b'\n', b'\r', window) {
        return i + 1;
    }
    // `pending[limit]` is the first byte of the next piece. Step back while it is a UTF-8
    // continuation byte, so a character is not split, at most 3 bytes (the longest sequence is 4).
    let mut end = limit;
    while end > limit.saturating_sub(3) && end > 1 && is_continuation(pending[end]) {
        end -= 1;
    }
    if is_continuation(pending[end]) { limit } else { end }
}

fn is_continuation(b: u8) -> bool {
    b & 0xC0 == 0x80
}
