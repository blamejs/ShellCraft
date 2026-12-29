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
        let needed = self.head.len() + into_head.len();
        if needed > self.head.capacity() {
            // Keep geometric growth while preventing a final read from reserving beyond the head cap.
            let capacity = self.head.capacity().saturating_mul(2).max(needed).max(8).min(self.cap);
            self.head.reserve_exact(capacity - self.head.len());
        }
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
        // Reuse a full ring without giving the returned stream spare capacity.
        let tail = if self.tail.len() == self.tail.capacity() { std::mem::take(&mut self.tail).into() } else { self.tail.drain(..).collect() };
        Stream { head: std::mem::take(&mut self.head), tail, total: self.total }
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
        while let Some(i) = memchr::memchr(b'\n', data) {
            let (line, rest) = data.split_at(i);
            let end = if self.buf.is_empty() && line.len() < self.max {
                line
            } else {
                self.append(line, emit);
                self.buf.as_slice()
            };
            let end = end.strip_suffix(b"\r").unwrap_or(end);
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

/// Checks the line splitter and the capped buffer on `data`, for the hostile-input sweep and the
/// fuzz targets. The first byte picks the line limit and the cap, the second the size of the reads,
/// and the rest is the stream. Returns the first rule the output breaks.
///
/// The rules: reads of any size give the same lines and the same capture; no line holds a `\n` or
/// is longer than the limit; the pieces match each original line after removing its line break
/// and applying the limit; every line of a stream that is valid UTF-8 is valid UTF-8; and the
/// capture holds the stream's first `cap` bytes, its length, and a tail that ends the stream.
#[cfg(any(test, feature = "fuzzing"))]
pub(crate) fn check(data: &[u8]) -> Result<(), String> {
    let (params, body) = data.split_at(data.len().min(2));
    let pick = params.first().copied().unwrap_or(0);
    let read = 1 + usize::from(params.get(1).copied().unwrap_or(0) % 17);
    let max = usize::from(pick % 64);

    let split = |chunks: &mut dyn Iterator<Item = &[u8]>| {
        let mut out = Vec::new();
        let mut lines = Lines::new(max);
        for chunk in chunks {
            lines.feed(chunk, &mut |l| out.push(l.to_vec()));
        }
        lines.finish(&mut |l| out.push(l.to_vec()));
        out
    };
    let whole = split(&mut std::iter::once(body));
    if split(&mut body.chunks(read)) != whole || split(&mut body.chunks(1)) != whole {
        return Err(format!("reads of {read} bytes or of 1 byte give other lines than one read"));
    }
    let limit = max.max(MIN_LINE);
    if let Some(line) = whole.iter().find(|l| l.len() > limit || l.contains(&b'\n')) {
        return Err(format!("a line of {} bytes breaks the limit of {limit} or holds a line break", line.len()));
    }
    check_lines(body, limit, &whole)?;
    if std::str::from_utf8(body).is_ok() && whole.iter().any(|l| std::str::from_utf8(l).is_err()) {
        return Err("a line of a valid UTF-8 stream is not valid UTF-8".to_owned());
    }

    let cap = usize::from(pick) * 3;
    check_capture(body, cap, read)?;
    // The stream repeated past a cap above the tail limit, so that the tail limit applies.
    if !body.is_empty() {
        let long = body.repeat((2 * TAIL_KEEP + cap) / body.len() + 1);
        check_capture(&long, TAIL_KEEP + cap, read * 997)?;
    }
    Ok(())
}

#[cfg(any(test, feature = "fuzzing"))]
fn check_lines(body: &[u8], limit: usize, whole: &[Vec<u8>]) -> Result<(), String> {
    let mut emitted = whole.iter().map(Vec::as_slice);
    for (i, line) in body.split_inclusive(|&b| b == b'\n').enumerate() {
        let mut rest = match line.strip_suffix(b"\n") {
            Some(line) => line.strip_suffix(b"\r").unwrap_or(line),
            None => line,
        };
        loop {
            let len = match rest.get(..limit) {
                Some(prefix) => reference_cut(prefix),
                None => rest.len(),
            };
            let (expected, remaining) = rest.split_at(len);
            if emitted.next() != Some(expected) {
                return Err(format!("the emitted pieces for line {} do not match the stream at limit {limit}", i + 1));
            }
            if remaining.is_empty() {
                break;
            }
            rest = remaining;
        }
    }
    if emitted.next().is_some() {
        return Err("the splitter emitted an extra piece after the last line".to_owned());
    }
    Ok(())
}

#[cfg(any(test, feature = "fuzzing"))]
fn reference_cut(prefix: &[u8]) -> usize {
    for width in 1..=3 {
        let start = prefix.len().saturating_sub(width);
        let Some((&lead, continuation)) = prefix.get(start..).and_then(<[u8]>::split_first) else {
            continue;
        };
        // Use the lead byte's width even when the stream contains invalid UTF-8.
        let crosses_limit = match lead {
            0xC0..=0xDF => width < 2,
            0xE0..=0xEF => width < 3,
            0xF0..=0xF7 => true,
            _ => false,
        };
        if start > 0 && crosses_limit && continuation.iter().all(|b| matches!(b, 0x80..=0xBF)) {
            return start;
        }
    }
    prefix.len()
}

/// Checks what [`Capped`] keeps of `body` with `cap`, read in one piece and in pieces of `read`.
#[cfg(any(test, feature = "fuzzing"))]
fn check_capture(body: &[u8], cap: usize, read: usize) -> Result<(), String> {
    let capture = |chunks: &mut dyn Iterator<Item = &[u8]>| {
        let mut capped = Capped::new(cap);
        for chunk in chunks {
            capped.push(chunk);
        }
        capped.take()
    };
    let stream = capture(&mut std::iter::once(body));
    if capture(&mut body.chunks(read)) != stream {
        return Err(format!("reads of {read} bytes give another capture than one read"));
    }
    let over = body.get(cap..).unwrap_or_default();
    let tail = over.get(over.len().saturating_sub(TAIL_KEEP.min(cap))..).unwrap_or_default();
    if stream.head != body.get(..cap.min(body.len())).unwrap_or_default()
        || stream.total != u64::try_from(body.len()).unwrap_or(u64::MAX)
        || stream.tail != tail
    {
        return Err(format!("a stream of {} bytes capped at {cap} is captured wrong", body.len()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Streams that cross every case of the line splitter: CRLF and lone `\r`, empty lines, lines
    /// longer than the limit, multi-byte UTF-8 at the limit and bytes that are not UTF-8.
    const SEEDS: [&[u8]; 3] = [
        b"\x05\x03one\r\ntwo\n\nthree\rfour\r\r\nabcdefghijklmnop\r\n",
        "\x07\x02abc\u{e9}d\u{20ac}\u{1f600}x\r\n\u{20ac}\u{20ac}\u{20ac}\n\u{e9}".as_bytes(),
        b"\x40\x10\xff\xfe\xc3\r\n\xe2\x82\n\xf0\x9f\x98\r\r\r\n\n",
    ];

    #[test]
    fn hostile_streams_keep_the_line_and_capture_rules() {
        for (i, seed) in SEEDS.iter().enumerate() {
            assert_eq!(check(seed), Ok(()), "seed {i}");
            let label = format!("craft-process lines seed {i}");
            craft_testkit::hostile::hammer(&craft_testkit::hostile::HammerConfig::new(&label, 2_000), seed, |data| {
                if let Err(broken) = check(data) {
                    panic!("{broken}");
                }
            });
        }
    }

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
        assert!(!got.is_empty());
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
