//! Streaming clipboard text encoding for a terminal's input stream.

const OPEN: &[u8] = b"\x1b[200~";
const CLOSE: &[u8] = b"\x1b[201~";

/// The terminal's paste mode when the writer starts this paste.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteMode {
    /// Write normalized text by itself.
    Plain,
    /// Wrap retained text in a single pair of xterm bracketed-paste markers.
    Bracketed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Frame {
    Plain,
    Ready,
    Open,
    Closed,
}

/// The progress of an encoding step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasteProgress {
    /// Bytes written at the start of the supplied output buffer.
    pub written: usize,
    /// Whether the paste has no further bytes to produce.
    pub finished: bool,
}

/// Encodes one paste into caller-owned buffers without allocating.
///
/// LF and CRLF become CR. Within the C0 range, only tab, form feed and CR are emitted. Other text
/// keeps its UTF-8 bytes. The writer picks the mode when it starts sending this paste and keeps any
/// unwritten output from a partial transport write before asking for more. One output chunk can
/// split a UTF-8 character or a framing marker.
pub struct PasteEncoder<'a> {
    text: &'a [u8],
    pending: &'static [u8],
    frame: Frame,
}

impl<'a> PasteEncoder<'a> {
    /// Starts a paste using the current terminal mode.
    pub const fn new(text: &'a str, mode: PasteMode) -> Self {
        let frame = match mode {
            PasteMode::Plain => Frame::Plain,
            PasteMode::Bracketed => Frame::Ready,
        };
        Self { text: text.as_bytes(), pending: &[], frame }
    }

    /// Writes the next chunk and advances the encoder.
    ///
    /// Each call consumes at most the output buffer length in source bytes, plus a single lookahead
    /// for a CRLF at its boundary. A chunk that discards controls may write zero bytes while the
    /// paste is still pending. The writer can schedule another step when it has capacity.
    #[must_use]
    pub fn fill(&mut self, output: &mut [u8]) -> PasteProgress {
        let mut written = 0;
        let mut budget = output.len();

        while written < output.len() {
            if !self.pending.is_empty() {
                let count = self.pending.len().min(output.len() - written);
                output[written..written + count].copy_from_slice(&self.pending[..count]);
                self.pending = &self.pending[count..];
                written += count;
                continue;
            }

            let Some(&next) = self.text.first() else {
                if self.frame == Frame::Open {
                    self.frame = Frame::Closed;
                    self.pending = CLOSE;
                    continue;
                }
                break;
            };
            if budget == 0 {
                break;
            }

            if discard(next) {
                self.text = &self.text[1..];
                budget -= 1;
                continue;
            }
            if self.frame == Frame::Ready {
                self.frame = Frame::Open;
                self.pending = OPEN;
                continue;
            }

            if matches!(next, b'\r' | b'\n') {
                let crlf = next == b'\r' && self.text.get(1) == Some(&b'\n');
                let count = 1 + usize::from(crlf);
                self.text = &self.text[count..];
                budget = budget.saturating_sub(count);
                output[written] = b'\r';
                written += 1;
                continue;
            }

            let limit = self.text.len().min(budget).min(output.len() - written);
            let span = &self.text[..limit];
            let count = copy_prefix(span);
            output[written..written + count].copy_from_slice(&span[..count]);
            self.text = &self.text[count..];
            written += count;
            budget -= count;
        }

        PasteProgress { written, finished: self.text.is_empty() && self.pending.is_empty() && self.frame != Frame::Open }
    }
}

fn discard(byte: u8) -> bool {
    byte < b' ' && !matches!(byte, b'\t' | b'\n' | 0x0C | b'\r')
}

fn copy_prefix(bytes: &[u8]) -> usize {
    const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
    let (words, tail) = bytes.as_chunks::<8>();
    for (index, word) in words.iter().enumerate() {
        // A byte is below 0x20 only if its three high bits are all clear. Fold those bits
        // into each byte's top bit to let ordinary text skip the per-byte normalization check.
        let bits = u64::from_ne_bytes(*word);
        if (bits | (bits << 1) | (bits << 2)) & HIGH_BITS != HIGH_BITS
            && let Some(offset) = word.iter().position(|&byte| !copy_as_is(byte))
        {
            return index * word.len() + offset;
        }
    }
    bytes.len() - tail.len() + tail.iter().position(|&byte| !copy_as_is(byte)).unwrap_or(tail.len())
}

fn copy_as_is(byte: u8) -> bool {
    byte >= b' ' || matches!(byte, b'\t' | 0x0C)
}
