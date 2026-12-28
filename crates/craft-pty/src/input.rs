//! A fixed-capacity byte queue for input waiting to be written to a PTY.

use std::fmt;

/// The input does not fit in the free space of an [`InputBuffer`]; nothing was queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Full {
    /// The bytes the buffer could take at the time.
    pub free: usize,
}

impl fmt::Display for Full {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the input buffer has room for {} more bytes", self.free)
    }
}

impl std::error::Error for Full {}

/// A ring of bytes with a capacity fixed at construction.
///
/// Its storage is allocated once, in [`InputBuffer::new`]; pushing and consuming do not allocate.
/// A full buffer is backpressure: [`try_push`](Self::try_push) refuses input that does not fit,
/// whole, and [`push_partial`](Self::push_partial) takes what fits and says how much, so the
/// caller keeps the rest until the PTY has taken some of the queue. Nothing is dropped.
pub struct InputBuffer {
    buf: Box<[u8]>,
    head: usize,
    len: usize,
}

impl InputBuffer {
    /// An empty buffer that holds at most `capacity` bytes.
    pub fn new(capacity: usize) -> Self {
        Self { buf: vec![0; capacity].into_boxed_slice(), head: 0, len: 0 }
    }

    /// The most bytes the buffer holds.
    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    /// The bytes queued.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether no byte is queued.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The bytes that can still be queued.
    pub fn free(&self) -> usize {
        self.buf.len() - self.len
    }

    /// Queues all of `bytes`, or none of them when they do not fit. Use it for a key press or a
    /// short sequence that must reach the PTY in one piece.
    pub fn try_push(&mut self, bytes: &[u8]) -> Result<(), Full> {
        if bytes.len() > self.free() {
            return Err(Full { free: self.free() });
        }
        self.copy_in(bytes);
        Ok(())
    }

    /// Queues as much of `bytes` as fits and returns how many bytes it queued. Use it for a paste,
    /// and push the rest once the queue has drained.
    pub fn push_partial(&mut self, bytes: &[u8]) -> usize {
        let n = bytes.len().min(self.free());
        self.copy_in(&bytes[..n]);
        n
    }

    /// The oldest queued bytes that lie next to each other in the ring. When the queue wraps
    /// around the end of the ring this is only its first part; the rest follows once it is
    /// consumed.
    pub fn front(&self) -> &[u8] {
        let end = (self.head + self.len).min(self.buf.len());
        &self.buf[self.head..end]
    }

    /// The first `scratch.len()` queued bytes, or the whole queue when it is smaller.
    /// A wrapped prefix is copied into the caller's scratch space.
    #[cfg(unix)]
    pub(crate) fn prefix<'a>(&'a self, scratch: &'a mut [u8]) -> &'a [u8] {
        let first = self.front();
        let count = self.len.min(scratch.len());
        if first.len() >= count {
            return &first[..count];
        }
        let (head, tail) = scratch[..count].split_at_mut(first.len());
        head.copy_from_slice(first);
        tail.copy_from_slice(&self.buf[..tail.len()]);
        &scratch[..count]
    }

    /// Removes the first `n` queued bytes, or every byte when fewer are queued.
    pub fn consume(&mut self, n: usize) {
        let n = n.min(self.len);
        self.len -= n;
        self.head = if self.len == 0 { 0 } else { (self.head + n) % self.buf.len() };
    }

    /// Removes every queued byte.
    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    fn copy_in(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let cap = self.buf.len();
        let tail = (self.head + self.len) % cap;
        let first = bytes.len().min(cap - tail);
        self.buf[tail..tail + first].copy_from_slice(&bytes[..first]);
        let rest = bytes.len() - first;
        self.buf[..rest].copy_from_slice(&bytes[first..]);
        self.len += bytes.len();
    }
}

impl fmt::Debug for InputBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputBuffer").field("capacity", &self.capacity()).field("len", &self.len).finish()
    }
}

#[cfg(all(unix, test))]
mod tests {
    use super::*;

    #[test]
    fn a_canonical_prefix_keeps_queued_bytes_in_order_across_wrap() {
        let mut buffer = InputBuffer::new(8);
        buffer.try_push(b"012345a\xc3").unwrap();
        buffer.consume(6);
        buffer.try_push(b"\xa9\nb").unwrap();
        let mut scratch = [0; 5];
        let prefix = buffer.prefix(&mut scratch);
        assert_eq!(prefix, "aé\nb".as_bytes());
        assert_eq!(crate::paste::chunk_len(prefix, 2), 1);
        assert_eq!(crate::paste::chunk_len(prefix, 4), 4);
    }
}
