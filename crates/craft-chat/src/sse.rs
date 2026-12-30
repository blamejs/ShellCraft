//! [`SseDecoder`]: an incremental decoder for a stream of server-sent events.
//!
//! It follows the event stream format of the HTML standard
//! (https://html.spec.whatwg.org/multipage/server-sent-events.html#event-stream-interpretation):
//! lines end with CR LF, LF or CR, a byte order mark at the start is skipped, lines starting with
//! a colon are comments, `event` sets the event type, `data` lines are joined with LF, and a blank
//! line ends an event. An event with no `data` line is not delivered. The `id` and `retry` fields
//! are read and ignored, because a model call is never resumed on a new connection. Text that is
//! not valid UTF-8 is decoded with U+FFFD in place of the bad bytes, as the standard asks.
//!
//! Bytes can arrive split anywhere, inside a line ending or a multi-byte character included.
//! The decoder keeps one line and one event's data at a time, each at most the limit it was
//! made with. The data is held with the LF that ends its last line, one byte past the limit at
//! most, and that LF is dropped when the event ends.

use std::borrow::Cow;
use std::fmt;
use std::ops::ControlFlow;

/// One server-sent event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SseEvent {
    /// The event type, or empty when the event had no `event` field.
    pub event: String,
    /// The event's `data` lines, joined with LF.
    pub data: String,
}

/// Why a stream could not be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SseError {
    /// A line, or the data of one event, is longer than the decoder's limit.
    TooLarge,
}

impl fmt::Display for SseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("an event is larger than the limit"),
        }
    }
}

impl std::error::Error for SseError {}

const BOM: &[u8] = "\u{feff}".as_bytes();

/// Decodes server-sent events from bytes as they arrive.
#[derive(Debug)]
pub struct SseDecoder {
    limit: usize,
    line: Vec<u8>,
    after_cr: bool,
    first_line: bool,
    event: String,
    data: String,
}

impl SseDecoder {
    /// A decoder that refuses a line, or an event's data, longer than `limit` bytes.
    pub fn new(limit: usize) -> Self {
        Self { limit, line: Vec::new(), after_cr: false, first_line: true, event: String::new(), data: String::new() }
    }

    /// Decodes `chunk`, the next bytes of the stream, and appends the events it completes to
    /// `out`. After an error the rest of the stream cannot be decoded.
    pub fn feed(&mut self, mut chunk: &[u8], out: &mut Vec<SseEvent>) -> Result<(), SseError> {
        self.read_chunk(&mut chunk, |event| {
            out.push(event);
            ControlFlow::Continue(())
        })
    }

    /// Consumes bytes through the next complete event, leaving the rest of this chunk unread.
    #[cfg(feature = "http")]
    pub(crate) fn next_event(&mut self, chunk: &mut &[u8]) -> Result<Option<SseEvent>, SseError> {
        let mut completed = None;
        self.read_chunk(chunk, |event| {
            completed = Some(event);
            ControlFlow::Break(())
        })?;
        Ok(completed)
    }

    fn read_chunk(&mut self, chunk: &mut &[u8], mut emit: impl FnMut(SseEvent) -> ControlFlow<()>) -> Result<(), SseError> {
        while let Some((&first, rest)) = chunk.split_first() {
            if self.after_cr {
                self.after_cr = false;
                if first == b'\n' {
                    *chunk = rest;
                    continue;
                }
            }
            let end = if first == b'\n' || first == b'\r' { Some(0) } else { memchr::memchr2(b'\n', b'\r', chunk) };
            match end {
                Some(end) => {
                    let (line, rest) = chunk.split_at(end);
                    // Only a line started in a previous chunk needs to be copied into the buffer.
                    if !self.line.is_empty() {
                        self.push_line(line)?;
                    } else if line.len() > self.limit {
                        return Err(SseError::TooLarge);
                    }
                    self.after_cr = rest.first() == Some(&b'\r');
                    *chunk = rest.get(1..).unwrap_or_default();
                    if self.end_line(line, &mut emit)?.is_break() {
                        return Ok(());
                    }
                }
                None => {
                    self.push_line(chunk)?;
                    *chunk = &[];
                    break;
                }
            }
        }
        Ok(())
    }

    /// Returns a completed event's buffers before parsing the next event.
    #[cfg(feature = "http")]
    pub(crate) fn recycle_event(&mut self, mut completed: SseEvent) {
        // Keep one small pair of buffers through successive events. Large events release
        // their capacity once decoded instead of retaining it for the rest of the response.
        const MAX_RETAINED_CAPACITY: usize = 16 * 1024;
        if completed.event.capacity().saturating_add(completed.data.capacity()) <= MAX_RETAINED_CAPACITY {
            completed.event.clear();
            completed.data.clear();
            self.event = completed.event;
            self.data = completed.data;
        }
    }

    /// Ends the stream. Returns true when it stopped inside an event or a line, whose bytes are
    /// dropped, as the standard asks.
    pub fn finish(&mut self) -> bool {
        let pending = !self.line.is_empty() || !self.data.is_empty() || !self.event.is_empty();
        self.line.clear();
        self.data.clear();
        self.event.clear();
        self.after_cr = false;
        pending
    }

    fn push_line(&mut self, bytes: &[u8]) -> Result<(), SseError> {
        if self.line.len().saturating_add(bytes.len()) > self.limit {
            return Err(SseError::TooLarge);
        }
        self.line.extend_from_slice(bytes);
        Ok(())
    }

    fn end_line(&mut self, chunk_line: &[u8], emit: &mut impl FnMut(SseEvent) -> ControlFlow<()>) -> Result<ControlFlow<()>, SseError> {
        let mut bytes = if self.line.is_empty() { chunk_line } else { self.line.as_slice() };
        if std::mem::take(&mut self.first_line) {
            bytes = bytes.strip_prefix(BOM).unwrap_or(bytes);
        }
        let line = String::from_utf8_lossy(bytes);
        let result = match line {
            Cow::Borrowed(text) => Self::field(&mut self.event, &mut self.data, self.limit, text, emit),
            Cow::Owned(text) => Self::field(&mut self.event, &mut self.data, self.limit, &text, emit),
        };
        self.line.clear();
        result
    }

    fn field(
        event: &mut String,
        data: &mut String,
        limit: usize,
        line: &str,
        emit: &mut impl FnMut(SseEvent) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>, SseError> {
        if line.is_empty() {
            if data.is_empty() {
                event.clear();
            } else {
                data.pop();
                return Ok(emit(SseEvent { event: std::mem::take(event), data: std::mem::take(data) }));
            }
            return Ok(ControlFlow::Continue(()));
        }
        if line.starts_with(':') {
            return Ok(ControlFlow::Continue(()));
        }
        let (name, value) = match line.split_once(':') {
            Some((name, value)) => (name, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match name {
            "event" => {
                // Bytes that are not UTF-8 grow when replaced, so the decoded type is checked too.
                if value.len() > limit {
                    return Err(SseError::TooLarge);
                }
                event.clear();
                event.push_str(value);
            }
            "data" => {
                // `data` ends with the LF after the line before, which joins the two lines. The
                // LF this line adds is dropped when the event ends, so it is not counted.
                if data.len().saturating_add(value.len()) > limit {
                    return Err(SseError::TooLarge);
                }
                data.reserve(value.len().saturating_add(1));
                data.push_str(value);
                data.push('\n');
            }
            _ => {}
        }
        Ok(ControlFlow::Continue(()))
    }
}
