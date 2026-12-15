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
//! made with.

use std::borrow::Cow;
use std::fmt;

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
    /// Whether the current event has had a `data` line, which an empty `data` cannot tell.
    has_data: bool,
}

impl SseDecoder {
    /// A decoder that refuses a line, or an event's data, longer than `limit` bytes.
    pub fn new(limit: usize) -> Self {
        Self { limit, line: Vec::new(), after_cr: false, first_line: true, event: String::new(), data: String::new(), has_data: false }
    }

    /// Decodes `chunk`, the next bytes of the stream, and appends the events it completes to
    /// `out`. After an error the rest of the stream cannot be decoded.
    pub fn feed(&mut self, mut chunk: &[u8], out: &mut Vec<SseEvent>) -> Result<(), SseError> {
        while let Some((&first, rest)) = chunk.split_first() {
            if self.after_cr {
                self.after_cr = false;
                if first == b'\n' {
                    chunk = rest;
                    continue;
                }
            }
            match chunk.iter().position(|&b| b == b'\n' || b == b'\r') {
                Some(end) => {
                    let (line, rest) = chunk.split_at(end);
                    self.push_line(line)?;
                    self.after_cr = rest.first() == Some(&b'\r');
                    chunk = rest.get(1..).unwrap_or_default();
                    self.end_line(out)?;
                }
                None => {
                    self.push_line(chunk)?;
                    break;
                }
            }
        }
        Ok(())
    }

    /// Ends the stream. Returns true when it stopped inside an event or a line, whose bytes are
    /// dropped, as the standard asks.
    pub fn finish(&mut self) -> bool {
        let pending = !self.line.is_empty() || self.has_data || !self.event.is_empty();
        self.line.clear();
        self.data.clear();
        self.has_data = false;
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

    fn end_line(&mut self, out: &mut Vec<SseEvent>) -> Result<(), SseError> {
        let mut bytes = self.line.as_slice();
        if std::mem::take(&mut self.first_line) {
            bytes = bytes.strip_prefix(BOM).unwrap_or(bytes);
        }
        let line = String::from_utf8_lossy(bytes);
        let result = match line {
            Cow::Borrowed(text) => Self::field(&mut self.event, &mut self.data, &mut self.has_data, self.limit, text, out),
            Cow::Owned(text) => Self::field(&mut self.event, &mut self.data, &mut self.has_data, self.limit, &text, out),
        };
        self.line.clear();
        result
    }

    fn field(event: &mut String, data: &mut String, has_data: &mut bool, limit: usize, line: &str, out: &mut Vec<SseEvent>) -> Result<(), SseError> {
        if line.is_empty() {
            if std::mem::take(has_data) {
                out.push(SseEvent { event: std::mem::take(event), data: std::mem::take(data) });
            } else {
                event.clear();
            }
            return Ok(());
        }
        if line.starts_with(':') {
            return Ok(());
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
                // A line feed goes between data lines only, so `data` is always what the event
                // delivers and the limit counts no line feed after the last line.
                let separator = usize::from(*has_data);
                if data.len().saturating_add(separator).saturating_add(value.len()) > limit {
                    return Err(SseError::TooLarge);
                }
                if *has_data {
                    data.push('\n');
                }
                data.push_str(value);
                *has_data = true;
            }
            _ => {}
        }
        Ok(())
    }
}
