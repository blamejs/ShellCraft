//! A non-blocking I/O loop over one PTY master.

use std::io;
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::time::Duration;

use mio::unix::SourceFd;
use mio::{Events, Interest, Poll, Token};

use super::pty::{ForegroundGroup, LineControls, LineEffect, Pty, ReadResult, TermMode, WriteResult};
use crate::input::InputBuffer;
use crate::paste::{CANON_CHUNK, CANON_LINE_MAX, chunk_len};

const PTY: Token = Token(0);
const WAKE: Token = Token(1);

/// Wakes a [`PtyLoop`] that is waiting in [`PtyLoop::turn`], from any thread.
///
/// A wake costs one system call and does not allocate. Several wakes before the loop's next turn
/// end that turn once.
#[derive(Clone, Debug)]
pub struct LoopWaker {
    inner: Arc<mio::Waker>,
}

impl LoopWaker {
    /// Ends the loop's current or next wait, with [`Turn::woken`] set.
    pub fn wake(&self) -> io::Result<()> {
        self.inner.wake()
    }
}

/// What the PTY sent during one turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    /// Nothing was read.
    None,
    /// This many bytes were read into the caller's buffer.
    Data(usize),
    /// The terminal side closed. It is reported once.
    Closed,
}

/// What a turn did with a pending terminal reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplyWrite {
    /// No reply was attempted or the driver could not write it yet.
    Deferred,
    /// The number of reply bytes written.
    Written(usize),
    /// The active line discipline would consume or change bytes in this reply.
    ByteConflict,
    /// The terminal mode does not accept replies.
    ModeChanged,
    /// The terminal's foreground process group changed before the reply could be sent.
    ForegroundChanged,
}

/// ASCII reply bytes for the foreground job observed while parsing its query.
#[derive(Clone, Copy)]
pub struct TerminalReply<'a> {
    /// Bytes of the complete reply or the remainder after a partial write.
    pub bytes: &'a [u8],
    /// The requesting foreground process group.
    pub foreground: ForegroundGroup,
    /// A previous turn began writing this reply.
    pub continuation: bool,
}

/// What happened during one [`PtyLoop::turn`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Turn {
    /// The output read.
    pub output: Output,
    /// The bytes of queued input written to the PTY.
    pub written: usize,
    /// A [`LoopWaker`] woke the loop.
    pub woken: bool,
    /// Output is paused, or the turn was given an empty buffer, and the master has reported
    /// output since the loop last found it empty, so some may be waiting.
    pub output_waiting: bool,
    /// The line being written in canonical mode reached [`CANON_LINE_MAX`] bytes as the terminal's
    /// line editing counts them (the crate README lists the rules). The driver drops excess bytes,
    /// while the write still reports them as taken.
    pub line_overflow: bool,
}

/// A non-blocking I/O loop over one PTY master, for one thread.
///
/// The thread that owns the loop calls [`turn`](Self::turn) again and again. Each turn waits on
/// the master and on the loop's [`LoopWaker`] through the platform's poll (epoll on Linux,
/// kqueue on macOS and the BSDs), then writes at most one piece of queued input and reads at most
/// one burst of output. It never waits on a lock, the disk or another thread. Other threads hand
/// it work by whatever queue the owner reads and wake it with the waker; the owner moves their
/// input into [`input`](Self::input).
///
/// Backpressure works both ways without dropping anything:
///
/// - Output: while [`pause_output`](Self::pause_output) is on, the loop stops reading, the
///   kernel's PTY buffer fills, and the program's writes wait.
/// - Input: input stays in the fixed-capacity [`InputBuffer`] until the terminal takes it. A
///   program that does not read cannot block the loop, because the loop writes only while the
///   master is writable.
///
/// While the terminal is in canonical mode, each write is at most [`CANON_CHUNK`] bytes and ends
/// at a line boundary where the input has one ([`chunk_len`]). A line longer than
/// [`CANON_LINE_MAX`] still overflows the driver's line buffer; the turn that writes past the
/// limit sets [`Turn::line_overflow`].
///
/// Cost per turn: one poll call, at most one `write` and one `read`, one `tcgetattr` before each
/// write and after each read that returned data, to keep [`mode`](Self::mode) current, and in
/// canonical mode one bit test for each byte written (at most [`CANON_CHUNK`]). A turn
/// does not allocate; the event list, the input buffer and the waker are allocated in
/// [`new`](Self::new). An idle loop makes no system calls between events.
#[derive(Debug)]
pub struct PtyLoop {
    pty: Pty,
    poll: Poll,
    events: Events,
    waker: LoopWaker,
    input: InputBuffer,
    mode: TermMode,
    controls: LineControls,
    /// Bytes of the line in progress, written in canonical mode.
    line_len: usize,
    readable: bool,
    writable: bool,
    paused: bool,
    /// A write found the terminal side closed; output may still be waiting to be read.
    input_closed: bool,
    closed: bool,
}

impl PtyLoop {
    /// A loop over `pty` with an input buffer of `input_capacity` bytes.
    pub fn new(pty: Pty, input_capacity: usize) -> io::Result<Self> {
        let poll = Poll::new()?;
        let raw = pty.as_raw_fd();
        // Edge-triggered on both platforms: the loop keeps its own readiness flags and clears one
        // only when a read or write returns `WouldBlock`.
        poll.registry().register(&mut SourceFd(&raw), PTY, Interest::READABLE | Interest::WRITABLE)?;
        let waker = LoopWaker { inner: Arc::new(mio::Waker::new(poll.registry(), WAKE)?) };
        let (mode, controls) = pty.attrs()?;
        Ok(Self {
            pty,
            poll,
            events: Events::with_capacity(8),
            waker,
            input: InputBuffer::new(input_capacity),
            mode,
            controls,
            line_len: 0,
            readable: false,
            writable: false,
            paused: false,
            input_closed: false,
            closed: false,
        })
    }

    /// A waker for this loop, for another thread.
    pub fn waker(&self) -> LoopWaker {
        self.waker.clone()
    }

    /// The input waiting to be written.
    pub fn input(&mut self) -> &mut InputBuffer {
        &mut self.input
    }

    /// The PTY, for example to resize it.
    pub fn pty(&self) -> &Pty {
        &self.pty
    }

    /// The terminal modes read before the last write or after the last read that returned data.
    pub fn mode(&self) -> TermMode {
        self.mode
    }

    /// Whether the terminal side has closed and its last output has been read. Input still queued
    /// then stays in [`input`](Self::input).
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Whether writes have closed, even if buffered output remains to be read.
    pub fn is_input_closed(&self) -> bool {
        self.input_closed || self.closed
    }

    /// Stops reading output while `paused` is true, for example while the consumer's queue is
    /// full. Writing continues.
    pub fn pause_output(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// Runs one turn: waits up to `timeout` (`None` waits until something happens) for the
    /// master or the waker, then writes and reads. With an empty `out` it reads nothing. It does
    /// not wait when it already knows the master is ready for work it has, so input and output
    /// are never left waiting on an event that has already been delivered. After reporting
    /// `Output::Closed` once, subsequent turns return immediately with no work.
    pub fn turn(&mut self, out: &mut [u8], timeout: Option<Duration>) -> io::Result<Turn> {
        self.turn_with_reply(out, timeout, None).map(|(turn, _)| turn)
    }

    /// Runs a turn with a pending terminal reply. User input goes first unless a previous turn
    /// wrote part of this reply. The caller retains unsent reply bytes and sets `continuation`
    /// when passing the remainder back. If terminal mode no longer accepts replies, the caller
    /// discards pending replies instead of placing them in canonical or echoed input.
    pub fn turn_with_reply(&mut self, out: &mut [u8], timeout: Option<Duration>, reply: Option<TerminalReply<'_>>) -> io::Result<(Turn, ReplyWrite)> {
        let mut turn = Turn { output: Output::None, written: 0, woken: false, output_waiting: false, line_overflow: false };
        if self.closed {
            return Ok((turn, ReplyWrite::Deferred));
        }
        let reply = reply.filter(|reply| !reply.bytes.is_empty() && (reply.continuation || self.input.is_empty()));
        let has_input = reply.is_some() || !self.input.is_empty();
        let can_write = self.writable && !self.input_closed && has_input;
        let ready = (self.readable && !self.paused && !out.is_empty()) || can_write;
        let wait = if ready { Some(Duration::ZERO) } else { timeout };
        match self.poll.poll(&mut self.events, wait) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok((turn, ReplyWrite::Deferred)),
            Err(e) => return Err(e),
        }
        for event in &self.events {
            match event.token() {
                PTY => {
                    if event.is_readable() || event.is_read_closed() || event.is_error() {
                        self.readable = true;
                    }
                    if event.is_writable() || event.is_write_closed() {
                        self.writable = true;
                    }
                }
                WAKE => turn.woken = true,
                _ => {}
            }
        }
        let reply_write =
            if self.writable && !self.input_closed && has_input { self.write_for_turn(&mut turn, reply)? } else { ReplyWrite::Deferred };
        // An empty `out` reads nothing this turn: a read of 0 bytes would look like a closed
        // terminal.
        if self.readable && !self.paused && !out.is_empty() {
            match self.pty.read(out)? {
                ReadResult::Data(n) => {
                    turn.output = Output::Data(n);
                    self.refresh_mode();
                }
                ReadResult::WouldBlock => self.readable = false,
                ReadResult::Closed => {
                    self.closed = true;
                    turn.output = Output::Closed;
                }
            }
        }
        turn.output_waiting = (self.paused || out.is_empty()) && self.readable;
        Ok((turn, reply_write))
    }

    fn write_for_turn(&mut self, turn: &mut Turn, reply: Option<TerminalReply<'_>>) -> io::Result<ReplyWrite> {
        let mode_known = self.refresh_mode();
        if let Some(reply) = reply {
            if !mode_known || !self.mode.accepts_replies() {
                return Ok(ReplyWrite::ModeChanged);
            }
            if self.pty.foreground_group().ok() != Some(reply.foreground) {
                return Ok(ReplyWrite::ForegroundChanged);
            }
            if !self.controls.literal_reply(reply.bytes) {
                return Ok(ReplyWrite::ByteConflict);
            }
        }
        let canonical = self.mode.canonical;
        let first = reply.map_or_else(|| self.input.front(), |reply| reply.bytes);
        let mut scratch;
        let front = if reply.is_none() && canonical && first.len() < self.input.len().min(CANON_CHUNK + 1) {
            // The extra byte tells chunk_len whether the last permitted byte splits UTF-8.
            scratch = [0; CANON_CHUNK + 1];
            self.input.prefix(&mut scratch)
        } else {
            first
        };
        let n = if canonical { chunk_len(front, CANON_CHUNK) } else { front.len() };
        match self.pty.write(&front[..n])? {
            WriteResult::Wrote(k) => {
                if reply.is_some() {
                    return Ok(ReplyWrite::Written(k));
                }
                if canonical {
                    turn.line_overflow = track_line(&mut self.line_len, &self.controls, &front[..k]);
                }
                self.input.consume(k);
                turn.written = k;
            }
            WriteResult::WouldBlock => self.writable = false,
            WriteResult::Closed => {
                // Output can still be waiting after writes close. Read until the end.
                self.input_closed = true;
                self.writable = false;
                self.readable = true;
            }
        }
        Ok(ReplyWrite::Deferred)
    }

    /// Gives back the PTY. The loop's poll registration ends with it.
    pub fn into_pty(self) -> Pty {
        let raw = self.pty.as_raw_fd();
        // Deregistering cannot fail in a way the caller could act on; the poll is dropped next.
        let _ = self.poll.registry().deregister(&mut SourceFd(&raw));
        self.pty
    }

    fn refresh_mode(&mut self) -> bool {
        // A failed read keeps the last known attributes; the next write or read tries again.
        if let Ok((mode, controls)) = self.pty.attrs() {
            self.mode = mode;
            self.controls = controls;
            if !mode.canonical {
                self.line_len = 0;
            }
            true
        } else {
            false
        }
    }
}

/// Counts `piece`, written in canonical mode, into `line_len`, the bytes of the line in progress,
/// and returns whether the line reached [`CANON_LINE_MAX`] bytes before a byte that ends or clears
/// it, so that the driver had no room left for its line feed. Erase characters shorten the line.
fn track_line(line_len: &mut usize, controls: &LineControls, piece: &[u8]) -> bool {
    let mut overflow = false;
    for &b in piece {
        match controls.effect(b) {
            LineEffect::Byte => {
                *line_len = line_len.saturating_add(1).min(CANON_LINE_MAX);
                overflow |= *line_len >= CANON_LINE_MAX;
            }
            LineEffect::Ignored => {}
            LineEffect::End | LineEffect::Clear => *line_len = 0,
            LineEffect::Erase => *line_len = line_len.saturating_sub(1),
        }
    }
    overflow
}
