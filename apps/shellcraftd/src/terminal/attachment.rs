//! Bounded, readiness-driven I/O for one native terminal attachment.

use std::io::{self, Read, Write};
use std::num::NonZeroU32;
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::{Duration, Instant};

use interprocess::local_socket::traits::StreamCommon as _;
use interprocess::os::unix::uds_local_socket::Stream;
use mio::unix::SourceFd;
use mio::{Events, Interest, Poll, Token};
use shellcraft_host_core::InProcessSession;
use shellcraft_proto::session::{InputRejected, ScreenCell, ScreenPosition, ScreenSize, SessionId, TerminalSession};
use shellcraft_proto::wire::screen::{PART_HEADER_BYTES, PartHeader, encode_cell};
use shellcraft_proto::wire::terminal::{Attach, InputAck, MAX_NATIVE_SCREEN, Status};
use shellcraft_proto::wire::{FrameHeader, FrameKind, HEADER_BYTES, MAX_PAYLOAD_BYTES};

const LISTENER: Token = Token(0);
const TERMINAL: Token = Token(1);
const CHILD: Token = Token(2);
const CLIENT: Token = Token(3);
const ATTACH_TIMEOUT: Duration = Duration::from_secs(5);
const REFRESH_INTERVAL: Duration = Duration::from_millis(16);
const HISTORY_ROWS: usize = 1_000;
const MAX_ROWS: usize = MAX_NATIVE_SCREEN.rows as usize;
const MAX_UPDATE_BYTES: usize = MAX_ROWS * (HEADER_BYTES + PART_HEADER_BYTES + 1 + 4 * MAX_NATIVE_SCREEN.columns as usize);

pub(super) fn run(listener: UnixListener, id: SessionId, size: ScreenSize, ready: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let mut poll = Poll::new()?;
    poll.registry().register(&mut SourceFd(&listener.as_raw_fd()), LISTENER, Interest::READABLE)?;
    let (mut child_events, notify) = UnixStream::pair()?;
    child_events.set_nonblocking(true)?;
    let _signals = SignalRegistration(signal_hook::low_level::pipe::register(signal_hook::consts::SIGCHLD, notify)?);
    poll.registry().register(&mut SourceFd(&child_events.as_raw_fd()), CHILD, Interest::READABLE)?;
    let helper = std::env::current_exe()?.with_file_name("craft-pty-helper");
    let mut session = InProcessSession::login_shell(id, size, HISTORY_ROWS, None, &helper)?.wait()?;
    let result = ready().and_then(|()| serve(&listener, &mut child_events, &mut poll, &mut session));
    let teardown = session.close_and_wait();
    result.and(teardown)
}

fn serve(listener: &UnixListener, child_events: &mut UnixStream, poll: &mut Poll, session: &mut InProcessSession) -> io::Result<()> {
    let mut events = Events::with_capacity(8);
    let mut peer: Option<Peer> = None;
    let mut accepting = false;
    let mut terminal_interest = None;
    let mut output_closed = false;
    let mut input_overflow = false;
    let until_first_attach = Instant::now() + ATTACH_TIMEOUT;
    let mut had_attachment = false;
    loop {
        let dropped_replies = session.dropped_query_replies();
        let progress = session.poll()?;
        output_closed |= progress.output_closed;
        input_overflow |= progress.input_line_overflow;
        // Discarding a reply can expose another on the same writable edge.
        let mut immediate = progress.bytes_read != 0 || progress.bytes_written != 0 || session.dropped_query_replies() != dropped_replies;
        let mut deadline = (!had_attachment).then_some(until_first_attach);
        let now = Instant::now();
        if let Some(client) = &mut peer {
            let status = Status { phase: session.phase(), output_closed };
            let result = client.step(session, status, &mut input_overflow, now);
            match result {
                Ok(PeerStep::Close) => return Ok(()),
                Ok(PeerStep::Continue { made_input_progress, next_refresh }) => {
                    had_attachment |= client.attached;
                    deadline = earliest(deadline.filter(|_| !had_attachment), next_refresh);
                    immediate |= made_input_progress;
                }
                Err(_) => {
                    input_overflow |= client.overflow_in_flight;
                    deregister_client(poll, client);
                    peer = None;
                }
            }
        }
        if accepting {
            accepting = accept(poll, listener, &mut peer)?;
            immediate |= accepting;
            deadline = earliest(deadline, peer.as_ref().filter(|client| !client.attached).map(|client| client.attach_deadline));
        }
        if !had_attachment && now >= until_first_attach {
            return Ok(());
        }
        let wants_write = session.has_pending_input();
        if let Some(source) = session.pty_source() {
            let interest = if wants_write { Interest::READABLE | Interest::WRITABLE } else { Interest::READABLE };
            let raw_fd = source.as_raw_fd();
            let mut source = SourceFd(&raw_fd);
            match terminal_interest {
                None => poll.registry().register(&mut source, TERMINAL, interest)?,
                Some(previous) if previous != interest => poll.registry().reregister(&mut source, TERMINAL, interest)?,
                Some(_) => {}
            }
            terminal_interest = Some(interest);
        }
        let wait = if immediate { Some(Duration::ZERO) } else { deadline.map(|time| time.saturating_duration_since(now)) };
        match poll.poll(&mut events, wait) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        }
        for event in &events {
            match event.token() {
                LISTENER => accepting = true,
                CHILD => drain_child_wake(child_events)?,
                CLIENT if let Some(client) = &mut peer => {
                    client.readable |= event.is_readable() || event.is_read_closed() || event.is_error();
                    client.writable |= event.is_writable() || event.is_write_closed() || event.is_error();
                }
                _ => {}
            }
        }
    }
}

fn earliest(first: Option<Instant>, second: Option<Instant>) -> Option<Instant> {
    match (first, second) {
        (Some(first), Some(second)) => Some(first.min(second)),
        (Some(time), None) | (None, Some(time)) => Some(time),
        (None, None) => None,
    }
}

struct SignalRegistration(signal_hook::SigId);

impl Drop for SignalRegistration {
    fn drop(&mut self) {
        signal_hook::low_level::unregister(self.0);
    }
}

fn drain_child_wake(source: &mut UnixStream) -> io::Result<()> {
    let mut buffer = [0; 128];
    loop {
        match source.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

fn accept(poll: &Poll, listener: &UnixListener, peer: &mut Option<Peer>) -> io::Result<bool> {
    for _ in 0..8 {
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let stream = Stream::from(stream);
        let uid = rustix::process::geteuid().as_raw();
        if peer.is_none() && stream.peer_creds().is_ok_and(|credential| credential.euid() == Some(uid)) {
            stream.inner().set_nonblocking(true)?;
            poll.registry().register(&mut SourceFd(&stream.inner().as_raw_fd()), CLIENT, Interest::READABLE | Interest::WRITABLE)?;
            *peer = Some(Peer::new(stream));
        }
    }
    Ok(true)
}

fn deregister_client(poll: &Poll, client: &Peer) {
    let _ = poll.registry().deregister(&mut SourceFd(&client.stream.inner().as_raw_fd()));
}

enum PeerStep {
    Continue { made_input_progress: bool, next_refresh: Option<Instant> },
    Close,
}

struct Peer {
    stream: Stream,
    input: Box<[u8]>,
    length: usize,
    header: Option<FrameHeader>,
    outgoing: Vec<u8>,
    sent: usize,
    readable: bool,
    writable: bool,
    attached: bool,
    attach_deadline: Instant,
    last_status: Option<Status>,
    last_cursor: Option<ScreenPosition>,
    sequence: u64,
    force_keyframe: bool,
    next_frame: Instant,
    overflow_in_flight: bool,
}

impl Peer {
    fn new(stream: Stream) -> Self {
        let now = Instant::now();
        Self {
            stream,
            input: vec![0; HEADER_BYTES + MAX_PAYLOAD_BYTES].into_boxed_slice(),
            length: 0,
            header: None,
            outgoing: Vec::with_capacity(MAX_UPDATE_BYTES + 4 * HEADER_BYTES + 16),
            sent: 0,
            readable: false,
            writable: true,
            attached: false,
            attach_deadline: now + ATTACH_TIMEOUT,
            last_status: None,
            last_cursor: None,
            sequence: 0,
            force_keyframe: true,
            next_frame: now,
            overflow_in_flight: false,
        }
    }

    fn step(&mut self, session: &mut InProcessSession, status: Status, input_overflow: &mut bool, now: Instant) -> io::Result<PeerStep> {
        let mut made_input_progress = false;
        // An explicit close takes precedence over a screen update the client may never read.
        let ready = self.readable && self.read_frame()?;
        if ready && self.attached && self.header.is_some_and(|header| header.kind() == FrameKind::Close && header.payload_bytes() == 0) {
            return Ok(PeerStep::Close);
        }
        self.flush()?;
        if self.outgoing.is_empty() && ready {
            made_input_progress = true;
            let header = self.header.take().ok_or_else(invalid_frame)?;
            let body = &self.input[HEADER_BYTES..self.length];
            self.length = 0;
            match header.kind() {
                FrameKind::Attach if !self.attached && header.sequence() == 0 => {
                    let attach = Attach::decode(body).map_err(io::Error::other)?;
                    if &attach.session_id != session.id().as_uuid().as_bytes() {
                        return Err(invalid_frame());
                    }
                    self.attached = true;
                }
                FrameKind::RequestKeyframe if self.attached && body.is_empty() => self.force_keyframe = true,
                FrameKind::Input if self.attached => {
                    let ack = input_ack(session.queue_input(body))?;
                    append_frame(&mut self.outgoing, FrameKind::InputAck, header.sequence(), &ack.encode())?;
                }
                _ => return Err(invalid_frame()),
            }
        }
        if !self.attached {
            if now >= self.attach_deadline {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "terminal attachment timed out"));
            }
            return Ok(PeerStep::Continue { made_input_progress, next_refresh: Some(self.attach_deadline) });
        }
        let cursor = session.cursor();
        let dirty = self.force_keyframe || self.last_cursor != Some(cursor) || session.changed_rows().next().is_some();
        let mut next_refresh = None;
        if self.outgoing.is_empty() {
            if self.last_status != Some(status) {
                append_frame(&mut self.outgoing, FrameKind::Status, 0, &status.encode())?;
                self.last_status = Some(status);
            }
            if dirty {
                if self.force_keyframe || now >= self.next_frame {
                    self.viewport(session, cursor)?;
                    self.next_frame = now + REFRESH_INTERVAL;
                } else {
                    next_refresh = Some(self.next_frame);
                }
            }
            if *input_overflow {
                append_frame(&mut self.outgoing, FrameKind::InputOverflow, 0, &[])?;
                *input_overflow = false;
                self.overflow_in_flight = true;
            }
        }
        self.flush()?;
        made_input_progress |= self.outgoing.is_empty() && (self.readable || (dirty && now >= self.next_frame));
        Ok(PeerStep::Continue { made_input_progress, next_refresh })
    }

    fn read_frame(&mut self) -> io::Result<bool> {
        loop {
            let needed = self.header.map_or(HEADER_BYTES, |header| HEADER_BYTES + header.payload_bytes());
            while self.length < needed {
                match self.stream.read(&mut self.input[self.length..needed]) {
                    Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                    Ok(count) => self.length += count,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        self.readable = false;
                        return Ok(false);
                    }
                    Err(error) => return Err(error),
                }
            }
            if self.header.is_some() {
                return Ok(true);
            }
            let bytes = self.input[..HEADER_BYTES].try_into().map_err(|_| invalid_frame())?;
            self.header = Some(FrameHeader::decode(bytes).map_err(io::Error::other)?);
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        while self.writable && self.sent < self.outgoing.len() {
            match self.stream.write(&self.outgoing[self.sent..]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(count) => self.sent += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => self.writable = false,
                Err(error) => return Err(error),
            }
        }
        if self.sent == self.outgoing.len() {
            self.outgoing.clear();
            self.sent = 0;
            self.overflow_in_flight = false;
        }
        Ok(())
    }

    fn viewport(&mut self, session: &mut InProcessSession, cursor: ScreenPosition) -> io::Result<()> {
        let size = session.size();
        let row_bytes = 1 + 4 * usize::from(size.columns);
        let max_rows = u16::try_from((MAX_PAYLOAD_BYTES - PART_HEADER_BYTES) / row_bytes).map_err(io::Error::other)?;
        let mut runs = [(0, 0); MAX_ROWS];
        let rows = (0..size.rows).filter(|_| self.force_keyframe);
        let damage = session.changed_rows().filter_map(|row| u16::try_from(row).ok()).filter(|_| !self.force_keyframe);
        let mut parts = 0_usize;
        for row in rows.chain(damage) {
            if let Some((first, count)) = parts.checked_sub(1).and_then(|previous| runs.get_mut(previous))
                && row == *first + *count
                && *count < max_rows
            {
                *count += 1;
            } else {
                runs[parts] = (row, 1);
                parts += 1;
            }
        }
        if parts == 0 {
            // A cursor-only delta still carries one row so the part represents the new cursor.
            runs[0] = (0, 1);
            parts = 1;
        }
        let sequence = self.sequence.checked_add(1).ok_or_else(invalid_frame)?;
        let (kind, base) = if self.force_keyframe { (FrameKind::Keyframe, 0) } else { (FrameKind::Delta, self.sequence) };
        let cursor_pair = (u16::try_from(cursor.row).map_err(io::Error::other)?, u16::try_from(cursor.column).map_err(io::Error::other)?);
        for (index, &(first_row, rows)) in runs[..parts].iter().enumerate() {
            let header = PartHeader { base, size, cursor: cursor_pair, index: index as u16, parts: parts as u16, first_row, rows };
            let payload = PART_HEADER_BYTES + row_bytes * usize::from(rows);
            self.outgoing.extend_from_slice(&FrameHeader::new(kind, sequence, payload).map_err(io::Error::other)?.encode());
            self.outgoing.extend_from_slice(&header.encode());
            for row in usize::from(first_row)..usize::from(first_row + rows) {
                self.outgoing.push(u8::from(session.row_wrapped(row).unwrap_or(false)));
                for column in 0..usize::from(size.columns) {
                    self.outgoing.extend_from_slice(&encode_cell(session.cell(row, column).unwrap_or(ScreenCell::Blank)));
                }
            }
        }
        append_frame(&mut self.outgoing, FrameKind::ScreenCommit, sequence, &[])?;
        session.clear_row_damage();
        self.sequence = sequence;
        self.last_cursor = Some(cursor);
        self.force_keyframe = false;
        Ok(())
    }
}

fn input_ack(result: Result<(), InputRejected>) -> io::Result<InputAck> {
    Ok(match result {
        Ok(()) => InputAck::Queued,
        Err(InputRejected::Full) => InputAck::Full,
        Err(InputRejected::Closed) => InputAck::Closed,
        Err(InputRejected::TooLarge { limit }) => {
            let limit = u32::try_from(limit).ok().and_then(NonZeroU32::new).ok_or_else(invalid_frame)?;
            InputAck::TooLarge { limit }
        }
    })
}

fn append_frame(output: &mut Vec<u8>, kind: FrameKind, sequence: u64, body: &[u8]) -> io::Result<()> {
    output.extend_from_slice(&FrameHeader::new(kind, sequence, body.len()).map_err(io::Error::other)?.encode());
    output.extend_from_slice(body);
    Ok(())
}

fn invalid_frame() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid terminal attachment frame")
}
