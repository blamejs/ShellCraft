//! Capped capture of an output stream, and the line splitter for line callbacks.

use std::collections::VecDeque;

/// The most a stream keeps of what came after its cap.
pub(crate) const TAIL_KEEP: usize = 16 * 1024;

/// The smallest line limit: the length of the longest UTF-8 character, so that every piece of a
/// line can hold a whole character.
pub(crate) const MIN_LINE: usize = 4;

/// What a run captured of one output stream.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Stream {
    /// The first bytes, up to the stream's cap.
    pub head: Vec<u8>,
    /// The last bytes that came after `head` filled, at most 16 KiB and at most the cap; empty
    /// when the stream fit in its cap. When the stream overran its cap by less than this keeps,
    /// `tail` holds everything after `head`.
    pub tail: Vec<u8>,
    /// How many bytes the program wrote to the stream in all.
    pub total: u64,
}

impl Stream {
    /// Whether the program wrote more than `head` holds.
    pub fn truncated(&self) -> bool {
        self.total > u64::try_from(self.head.len()).unwrap_or(u64::MAX)
    }

    /// `head` as text, with invalid UTF-8 replaced.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.head).into_owned()
    }

    /// The end of the stream as text: `tail` when the stream was truncated, otherwise `head`.
    pub fn end_text(&self) -> String {
        let end = if self.truncated() { &self.tail } else { &self.head };
        String::from_utf8_lossy(end).into_owned()
    }
}

impl std::fmt::Debug for Stream {
    /// Shows the lengths only: a program's output can hold secrets.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stream")
            .field("head", &format_args!("{} bytes", self.head.len()))
            .field("tail", &format_args!("{} bytes", self.tail.len()))
            .field("total", &self.total)
            .finish()
    }
}

/// A stream being captured: the head up to `cap`, then a tail of the last `tail_cap` bytes.
#[derive(Debug)]
pub(crate) struct Capped {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    cap: usize,
    tail_cap: usize,
    total: u64,
}

impl Capped {
    pub(crate) fn new(cap: usize) -> Self {
        Capped { head: Vec::new(), tail: VecDeque::new(), cap, tail_cap: TAIL_KEEP.min(cap), total: 0 }
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) {
        self.total = self.total.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        let room = self.cap.saturating_sub(self.head.len());
        let (into_head, rest) = bytes.split_at(room.min(bytes.len()));
        self.head.extend_from_slice(into_head);
        if rest.is_empty() || self.tail_cap == 0 {
            return;
        }
        if rest.len() >= self.tail_cap {
            self.tail.clear();
            let (_, last) = rest.split_at(rest.len() - self.tail_cap);
            self.tail.extend(last);
        } else {
            let over = (self.tail.len() + rest.len()).saturating_sub(self.tail_cap);
            self.tail.drain(..over.min(self.tail.len()));
            self.tail.extend(rest);
        }
    }

    pub(crate) fn take(&mut self) -> Stream {
        Stream { head: std::mem::take(&mut self.head), tail: self.tail.drain(..).collect(), total: self.total }
    }
}

/// Splits a stream into lines for a line callback. A line is delivered without its `\n`, and
/// without a `\r` before it. A line longer than `max` bytes is delivered in pieces of at most
/// `max` bytes, each cut before a UTF-8 character that would cross the limit. The buffer holds at most `max` bytes, or `max + 1` while a `\r` that filled it waits
/// for the next byte to show whether it ends the line.
#[derive(Debug)]
pub(crate) struct Lines {
    buf: Vec<u8>,
    max: usize,
    /// A piece of the current line was delivered because it reached `max`.
    cut: bool,
}

impl Lines {
    pub(crate) fn new(max: usize) -> Self {
        Lines { buf: Vec::new(), max: max.max(MIN_LINE), cut: false }
    }

    pub(crate) fn feed(&mut self, mut data: &[u8], emit: &mut dyn FnMut(&[u8])) {
        while let Some(i) = data.iter().position(|&b| b == b'\n') {
            let (line, rest) = data.split_at(i);
            self.append(line, emit);
            let end = self.buf.strip_suffix(b"\r").unwrap_or(&self.buf);
            // A line that ended exactly at a cut was delivered whole by the cut.
            if !(self.cut && end.is_empty()) {
                emit(end);
            }
            self.buf.clear();
            self.cut = false;
            data = rest.get(1..).unwrap_or_default();
        }
        self.append(data, emit);
    }

    /// Delivers the last line when the stream did not end with a line break.
    pub(crate) fn finish(&mut self, emit: &mut dyn FnMut(&[u8])) {
        if !self.buf.is_empty() {
            emit(&self.buf);
            self.buf.clear();
        }
    }

    fn append(&mut self, mut part: &[u8], emit: &mut dyn FnMut(&[u8])) {
        while !part.is_empty() {
            if self.buf.len() >= self.max {
                // A `\r` that filled the buffer is followed by more of the line: it is line content.
                emit(&self.buf);
                self.buf.clear();
                self.cut = true;
            }
            let room = self.max.saturating_sub(self.buf.len());
            let (now, later) = part.split_at(room.min(part.len()));
            self.buf.extend_from_slice(now);
            part = later;
            if self.buf.len() >= self.max && self.buf.last() != Some(&b'\r') {
                // The bytes of a UTF-8 character that the limit splits wait for the next piece.
                let end = complete_utf8_len(&self.buf);
                emit(self.buf.get(..end).unwrap_or_default());
                self.buf.drain(..end);
                self.cut = true;
            }
        }
    }
}

/// The length of `buf` without the bytes of a UTF-8 character that starts in its last 3 bytes
/// and does not end in it. All of `buf` when it ends on a character boundary, or when the
/// unfinished character is all it holds.
fn complete_utf8_len(buf: &[u8]) -> usize {
    let from = buf.len().saturating_sub(3);
    let lead = buf.iter().enumerate().skip(from).rev().find(|&(_, &b)| b & 0xC0 != 0x80);
    let Some((at, &b)) = lead else {
        return buf.len();
    };
    let need = match b {
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    };
    if at > 0 && at + need > buf.len() { at } else { buf.len() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_debug_shows_lengths_and_not_the_output() {
        let stream = Stream { head: b"token".to_vec(), tail: Vec::new(), total: 5 };
        assert_eq!(format!("{stream:?}"), "Stream { head: 5 bytes, tail: 0 bytes, total: 5 }");
    }

    fn lines(max: usize, chunks: &[&[u8]]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut lines = Lines::new(max);
        for chunk in chunks {
            lines.feed(chunk, &mut |l| out.push(l.to_vec()));
        }
        lines.finish(&mut |l| out.push(l.to_vec()));
        out
    }

    #[test]
    fn lines_join_across_reads_and_drop_their_line_endings() {
        let got = lines(64, &[b"one\r", b"\ntw", b"o\n\nthree"]);
        assert_eq!(got, [b"one".to_vec(), b"two".to_vec(), Vec::new(), b"three".to_vec()]);
    }

    #[test]
    fn a_long_line_arrives_in_pieces_no_longer_than_the_limit() {
        let got = lines(4, &[b"abcdefgh\nxy\n"]);
        assert!(got.iter().all(|l| l.len() <= 4));
        assert_eq!(got.concat(), b"abcdefghxy");
        // The line break right after a cut does not add an empty line.
        assert!(got.iter().all(|l| !l.is_empty()));
    }

    #[test]
    fn a_crlf_whose_cr_fills_the_limit_still_ends_the_line() {
        let v = |s: &[u8]| s.to_vec();
        assert_eq!(lines(4, &[b"abc\r\nd\n"]), [v(b"abc"), v(b"d")]);
        assert_eq!(lines(4, &[b"abc\r", b"\nd\n"]), [v(b"abc"), v(b"d")]);
        assert_eq!(lines(4, &[b"abcdefg\r\n"]), [v(b"abcd"), v(b"efg")]);
        // A `\r` that is not before a `\n` stays in the line.
        assert_eq!(lines(4, &[b"abc\r", b"de\n"]), [v(b"abc\r"), v(b"de")]);
    }

    #[test]
    fn a_character_the_limit_splits_arrives_whole_in_the_next_piece() {
        let v = |s: &str| s.as_bytes().to_vec();
        assert_eq!(lines(4, &["abcé\n".as_bytes()]), [v("abc"), v("é")]);
        let (head, rest) = "ab€d\n".as_bytes().split_at(3);
        assert_eq!(lines(4, &[head, rest]), [v("ab"), v("€d")]);
        // Bytes that are not UTF-8 are cut at the limit as they are.
        assert_eq!(lines(4, &[b"\xff\xfe\xfd\xfc\xfb\n"]), [b"\xff\xfe\xfd\xfc".to_vec(), b"\xfb".to_vec()]);
    }

    #[test]
    fn a_limit_below_the_longest_character_still_keeps_characters_whole() {
        assert_eq!(lines(0, &["€\n".as_bytes()]), ["€".as_bytes().to_vec()]);
        assert_eq!(lines(2, &["😀\n".as_bytes()]), ["😀".as_bytes().to_vec()]);
    }

    #[test]
    fn past_its_cap_a_stream_keeps_counting_and_keeps_its_last_bytes() {
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let mut capped = Capped::new(1000);
        for chunk in data.chunks(777) {
            capped.push(chunk);
        }
        let stream = capped.take();
        assert!(stream.truncated());
        assert_eq!(stream.total, data.len() as u64);
        assert_eq!(stream.head, data[..1000]);
        assert!(!stream.tail.is_empty() && stream.tail.len() <= 1000);
        assert!(data.ends_with(&stream.tail));
    }
}
