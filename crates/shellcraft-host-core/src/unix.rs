use std::collections::VecDeque;
use std::ffi::OsStr;
use std::io::{self, PipeReader, PipeWriter, Read};
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use craft_pty::{Child, ForegroundGroup, Output, PtyLoop, PtySize, ReplyWrite, Spawn, TerminalReply};
use craft_term_grid::{Cell, Grid, GridError, TerminalFeed, TerminalModel};
use shellcraft_model::{SessionEvent, SessionLifecycle};
use shellcraft_proto::session::{
    InputRejected, ScreenCell, ScreenPosition, ScreenSize, SessionEnd, SessionId, SessionPhase, SessionProgress, TerminalSession,
};

use crate::reply::Reply;

#[cfg(target_os = "linux")]
mod terminate;

const BURST_BYTES: usize = 64 * 1024;
const INPUT_BYTES: usize = 64 * 1024;
const MAX_PENDING_REPLIES: usize = 64;
const EXIT_CHECK_INTERVAL: Duration = Duration::from_millis(10);

/// Native terminal behavior selected before startup.
#[derive(Clone, Copy, Debug)]
pub struct SessionOptions {
    /// Enable automatic replies for programs reading from the PTY.
    pub query_replies: bool,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self { query_replies: true }
    }
}

/// A launch waiting for the native startup worker to finish.
pub struct PendingSession(Option<Receiver<io::Result<InProcessSession>>>);

impl PendingSession {
    /// Waits for the launch worker in the dedicated native host process.
    pub fn wait(mut self) -> io::Result<InProcessSession> {
        let launch = self.0.take().ok_or_else(|| io::Error::other("terminal launch already taken"))?;
        launch.recv().map_err(io::Error::other)?
    }

    /// Takes the launch result once available. The owner can keep processing other work meanwhile.
    pub fn try_take(&mut self) -> io::Result<Option<InProcessSession>> {
        let Some(receiver) = &self.0 else { return Ok(None) };
        match receiver.try_recv() {
            Ok(result) => {
                self.0 = None;
                result.map(Some)
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.0 = None;
                Err(io::Error::other("terminal startup worker stopped"))
            }
        }
    }
}

/// A fixed-size local shell with one owner, running independently of the window.
pub struct InProcessSession {
    io: Option<PtyLoop>,
    child: Option<Child>,
    reaper: Option<Reaper>,
    reaper_done: Option<thread::JoinHandle<io::Result<bool>>>,
    lifecycle: SessionLifecycle,
    size: ScreenSize,
    grid: Grid,
    feed: TerminalFeed,
    output: Box<[u8]>,
    replies: Option<ReplyQueue>,
    background: [u8; 3],
    dropped_query_replies: u64,
}

struct ReplyQueue {
    frames: VecDeque<Reply>,
    foreground: Option<ForegroundGroup>,
}

impl InProcessSession {
    /// The live PTY descriptor for host transports that multiplex terminal and client readiness.
    pub fn pty_source(&self) -> Option<BorrowedFd<'_>> {
        self.io.as_ref().filter(|io| !io.is_closed()).map(|io| io.pty().as_fd())
    }

    /// Whether the poller should watch the PTY for writable user input or terminal replies.
    pub fn has_pending_input(&mut self) -> bool {
        self.io.as_mut().is_some_and(|io| {
            !io.is_input_closed() && (!io.input().is_empty() || self.replies.as_ref().is_some_and(|replies| !replies.frames.is_empty()))
        })
    }

    /// Starts the user's login shell through the packaged PTY helper at an absolute path.
    ///
    /// The startup worker owns the launch while the caller can continue polling existing sessions.
    pub fn login_shell(id: SessionId, size: ScreenSize, history: usize, cwd: Option<&Path>, helper: &Path) -> io::Result<PendingSession> {
        Self::login_shell_with_options(id, size, history, cwd, helper, SessionOptions::default())
    }

    /// Starts the user's login shell with explicit native session options.
    pub fn login_shell_with_options(
        id: SessionId,
        size: ScreenSize,
        history: usize,
        cwd: Option<&Path>,
        helper: &Path,
        options: SessionOptions,
    ) -> io::Result<PendingSession> {
        let cwd = cwd.map(Path::to_path_buf);
        Self::begin_launch(id, size, history, helper, options, move || {
            let spawn = Spawn::login_shell();
            match cwd {
                Some(directory) => spawn.current_dir(directory),
                None => spawn,
            }
        })
    }

    /// Starts a locally configured program with the same PTY and screen dimensions.
    pub fn launch(id: SessionId, size: ScreenSize, history: usize, spawn: Spawn, helper: &Path) -> io::Result<PendingSession> {
        Self::launch_with_options(id, size, history, spawn, helper, SessionOptions::default())
    }

    /// Starts a locally configured program with explicit native session options.
    pub fn launch_with_options(
        id: SessionId,
        size: ScreenSize,
        history: usize,
        spawn: Spawn,
        helper: &Path,
        options: SessionOptions,
    ) -> io::Result<PendingSession> {
        Self::begin_launch(id, size, history, helper, options, || spawn)
    }

    fn begin_launch(
        id: SessionId,
        size: ScreenSize,
        history: usize,
        helper: &Path,
        options: SessionOptions,
        resolve: impl FnOnce() -> Spawn + Send + 'static,
    ) -> io::Result<PendingSession> {
        if size.rows == 0 || size.columns == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, GridError::Empty));
        }
        let (send, receive) = mpsc::sync_channel(1);
        let helper = PathBuf::from(helper);
        thread::Builder::new().name("shellcraft-terminal-launch".into()).spawn(move || {
            let result = Self::launch_on_worker(id, size, history, resolve(), &helper, options);
            // A dropped pending handle cancels delivery. A ready session then drops here and
            // its reaper takes responsibility for the child.
            let _ = send.try_send(result);
        })?;
        Ok(PendingSession(Some(receive)))
    }

    fn launch_on_worker(id: SessionId, size: ScreenSize, history: usize, spawn: Spawn, helper: &Path, options: SessionOptions) -> io::Result<Self> {
        let grid = Grid::new(usize::from(size.columns), usize::from(size.rows), history).map_err(|error| {
            let kind = match error {
                GridError::Empty | GridError::TooLarge => io::ErrorKind::InvalidInput,
                GridError::OutOfMemory => io::ErrorKind::OutOfMemory,
            };
            io::Error::new(kind, error)
        })?;
        let mut output = Vec::new();
        output.try_reserve_exact(BURST_BYTES).map_err(|error| io::Error::new(io::ErrorKind::OutOfMemory, error))?;
        output.resize(BURST_BYTES, 0);
        let output = output.into_boxed_slice();
        let replies = if options.query_replies {
            let mut frames = VecDeque::new();
            frames.try_reserve_exact(MAX_PENDING_REPLIES).map_err(|error| io::Error::new(io::ErrorKind::OutOfMemory, error))?;
            Some(ReplyQueue { frames, foreground: None })
        } else {
            None
        };
        let (reaper, reaper_done) = Reaper::start_worker(wait_for_handoff)?;
        let initial_size = PtySize { rows: size.rows, cols: size.columns, pixel_width: 0, pixel_height: 0 };
        let (pty, child) =
            spawn.env_default("TERM", Some(OsStr::new("dumb"))).env_default("COLORTERM", None).size(initial_size).spawn_on_worker(helper)?;
        let io = match PtyLoop::new(pty, INPUT_BYTES) {
            Ok(io) => io,
            Err(error) => {
                reaper.handoff(Resources { io: None, child: Some(child) });
                let _ = reaper_done.join();
                return Err(error);
            }
        };
        let mut lifecycle = SessionLifecycle::new(id);
        let _ = lifecycle.apply(SessionEvent::HostStarted);
        Ok(Self {
            io: Some(io),
            child: Some(child),
            reaper: Some(reaper),
            reaper_done: Some(reaper_done),
            lifecycle,
            size,
            grid,
            feed: TerminalFeed::new(),
            output,
            replies,
            background: [0; 3],
            dropped_query_replies: 0,
        })
    }

    /// Closes the session and waits for teardown before a dedicated host process exits.
    pub fn close_and_wait(mut self) -> io::Result<()> {
        self.finish_resources();
        if let Some(worker) = self.reaper_done.take() {
            match worker.join() {
                Ok(Ok(true)) => {}
                Ok(Ok(false)) => return Err(io::Error::other("terminal cleanup handoff failed")),
                Ok(Err(error)) => return Err(error),
                Err(_) => return Err(io::Error::other("terminal cleanup worker stopped")),
            }
        }
        Ok(())
    }

    fn finish_resources(&mut self) {
        if let Some(reaper) = self.reaper.take() {
            reaper.handoff(Resources { io: self.io.take(), child: self.child.take() });
        }
    }
}

impl TerminalSession for InProcessSession {
    type Error = io::Error;

    fn id(&self) -> SessionId {
        self.lifecycle.id()
    }

    fn phase(&self) -> SessionPhase {
        self.lifecycle.phase()
    }

    fn size(&self) -> ScreenSize {
        self.size
    }

    fn cursor(&self) -> ScreenPosition {
        let cursor = self.grid.cursor();
        ScreenPosition { row: cursor.row, column: cursor.column }
    }

    fn cell(&self, row: usize, column: usize) -> Option<ScreenCell> {
        self.grid.cell(row, column).map(screen_cell)
    }

    fn row_wrapped(&self, row: usize) -> Option<bool> {
        self.grid.row_wrapped(row)
    }

    fn history_len(&self) -> usize {
        self.grid.history_len()
    }

    fn history_cell(&self, row: usize, column: usize) -> Option<ScreenCell> {
        self.grid.history_cell(row, column).map(screen_cell)
    }

    fn history_row_wrapped(&self, row: usize) -> Option<bool> {
        self.grid.history_row_wrapped(row)
    }

    fn changed_rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.grid.changed_rows()
    }

    fn clear_row_damage(&mut self) {
        self.grid.clear_row_damage();
    }

    fn queue_input(&mut self, bytes: &[u8]) -> Result<(), InputRejected> {
        let Some(io) = &mut self.io else { return Err(InputRejected::Closed) };
        if io.is_input_closed() || self.lifecycle.phase() != SessionPhase::Live {
            return Err(InputRejected::Closed);
        }
        if bytes.len() > INPUT_BYTES {
            return Err(InputRejected::TooLarge { limit: INPUT_BYTES });
        }
        io.input().try_push(bytes).map_err(|_| InputRejected::Full)
    }

    fn poll(&mut self) -> io::Result<SessionProgress> {
        self.poll_for(Duration::ZERO)
    }
}

impl InProcessSession {
    /// Sets the default background RGB used for terminal queries until the palette changes again.
    ///
    /// The initial value is black. The most recent value is kept while the session is detached.
    pub fn set_background_color(&mut self, rgb: [u8; 3]) {
        self.background = rgb;
    }

    /// How many replies were discarded after queue pressure or a terminal mode change.
    pub fn dropped_query_replies(&self) -> u64 {
        self.dropped_query_replies
    }

    /// Services PTY readiness, waiting up to `max_wait` on the terminal's I/O.
    ///
    /// A host worker can use a positive deadline to sleep while the PTY has no work. A shell that
    /// exits while a descendant holds the PTY is detected no later than the end of the turn.
    /// After the PTY closes, a live child is checked at most every 10 ms when waiting is allowed.
    pub fn poll_for(&mut self, max_wait: Duration) -> io::Result<SessionProgress> {
        let Some(io) = &mut self.io else { return Ok(SessionProgress { output_closed: true, ..SessionProgress::default() }) };
        let ended = Self::observe_child(&mut self.lifecycle, self.child.as_ref(), io)?;
        let wait = if ended { Duration::ZERO } else { max_wait };
        if !wait.is_zero() && io.is_closed() && self.lifecycle.phase() == SessionPhase::Live {
            // The closed descriptor no longer supplies readiness. Pace the non-reaping exit check.
            thread::sleep(wait.min(EXIT_CHECK_INTERVAL));
        }
        let (turn, reply_written) = if let Some(replies) = &mut self.replies {
            let reply = replies.frames.front().zip(replies.foreground).map(|(reply, foreground)| TerminalReply {
                bytes: reply.bytes(),
                foreground,
                continuation: reply.continuation(),
            });
            let (turn, progress) = io.turn_with_reply(&mut self.output, Some(wait), reply)?;
            let (written, dropped) = replies.advance(progress, io.mode().accepts_replies());
            self.dropped_query_replies = self.dropped_query_replies.saturating_add(dropped);
            (turn, written)
        } else {
            (io.turn(&mut self.output, Some(wait))?, 0)
        };
        let bytes_read = match turn.output {
            Output::Data(count) => {
                let bytes = &self.output[..count];
                if !io.is_input_closed()
                    && io.mode().accepts_replies()
                    && let Some(replies) = &mut self.replies
                {
                    let mut foreground = None;
                    let mut displaced = 0;
                    let dropped = advance_output(&mut self.feed, &mut self.grid, bytes, self.background, |reply| {
                        let Some(group) = *foreground.get_or_insert_with(|| io.pty().foreground_group().ok()) else { return false };
                        if replies.foreground != Some(group) {
                            displaced += replies.clear();
                            replies.foreground = Some(group);
                        }
                        push_reply(&mut replies.frames, reply)
                    });
                    self.dropped_query_replies = self.dropped_query_replies.saturating_add(dropped + displaced);
                } else {
                    self.feed.advance(&mut self.grid, bytes);
                }
                count
            }
            Output::None | Output::Closed => 0,
        };
        if !wait.is_zero() {
            Self::observe_child(&mut self.lifecycle, self.child.as_ref(), io)?;
        }
        let output_closed = io.is_closed();
        if output_closed && matches!(self.lifecycle.phase(), SessionPhase::Ended(_)) {
            self.finish_resources();
        }
        Ok(SessionProgress { bytes_read, bytes_written: turn.written + reply_written, input_line_overflow: turn.line_overflow, output_closed })
    }

    fn observe_child(lifecycle: &mut SessionLifecycle, child: Option<&Child>, io: &mut PtyLoop) -> io::Result<bool> {
        // A descendant can keep the terminal open after the shell exits. Keep the shell
        // waitable until teardown, so cleanup can still signal its group safely.
        if lifecycle.phase() == SessionPhase::Live
            && let Some(child) = child
            && let Some(status) = child.observe_exit()?
        {
            io.input().clear();
            let _ = lifecycle.apply(SessionEvent::Ended(SessionEnd::ProcessExited { code: status.code }));
            return Ok(true);
        }
        Ok(false)
    }
}

impl ReplyQueue {
    fn advance(&mut self, progress: ReplyWrite, replies_allowed: bool) -> (usize, u64) {
        let (written, mut dropped) = match progress {
            ReplyWrite::Written(count) => {
                if self.frames.front_mut().is_some_and(|reply| reply.consume(count)) {
                    self.frames.pop_front();
                }
                (count, 0)
            }
            ReplyWrite::ByteConflict => {
                self.frames.pop_front();
                (0, 1)
            }
            ReplyWrite::ModeChanged | ReplyWrite::ForegroundChanged | ReplyWrite::Deferred => (0, 0),
        };
        if !replies_allowed || matches!(progress, ReplyWrite::ModeChanged | ReplyWrite::ForegroundChanged) {
            dropped += self.clear();
        }
        (written, dropped)
    }

    fn clear(&mut self) -> u64 {
        let dropped = self.frames.len() as u64;
        self.frames.clear();
        self.foreground = None;
        dropped
    }
}

fn push_reply(replies: &mut VecDeque<Reply>, reply: Reply) -> bool {
    if replies.len() == MAX_PENDING_REPLIES {
        // A program that writes before reading stdin can still finish writing.
        return false;
    }
    replies.push_back(reply);
    true
}

fn advance_output(feed: &mut TerminalFeed, grid: &mut Grid, bytes: &[u8], background: [u8; 3], mut queue_reply: impl FnMut(Reply) -> bool) -> u64 {
    let mut dropped = 0;
    feed.advance_with_queries(grid, bytes, |grid, query| {
        let cursor = grid.reported_cursor();
        if let Some(reply) = Reply::encode(query, ScreenPosition { row: cursor.row, column: cursor.column }, background)
            && !queue_reply(reply)
        {
            dropped += 1;
        }
    });
    dropped
}

impl Drop for InProcessSession {
    fn drop(&mut self) {
        self.finish_resources();
    }
}

fn screen_cell(cell: Cell) -> ScreenCell {
    match cell {
        Cell::Blank => ScreenCell::Blank,
        Cell::Single(c) => ScreenCell::Single(c),
        Cell::Wide(c) => ScreenCell::Wide(c),
        Cell::Continuation => ScreenCell::Continuation,
    }
}

struct Resources {
    io: Option<PtyLoop>,
    child: Option<Child>,
}

/// A one-shot handoff for the PTY and any child that still needs to be reaped.
struct Reaper {
    resources: Option<Arc<OnceLock<Resources>>>,
    signal: Option<PipeWriter>,
}

impl Reaper {
    fn start_worker(wait: impl FnOnce(PipeReader) -> io::Result<bool> + Send + 'static) -> io::Result<(Self, thread::JoinHandle<io::Result<bool>>)> {
        let (receiver, signal) = io::pipe()?;
        let resources = Arc::new(OnceLock::<Resources>::new());
        let worker_resources = Arc::clone(&resources);
        let worker = thread::Builder::new().name("shellcraft-terminal-reaper".into()).spawn(move || {
            let ready = wait(receiver)?;
            if ready && let Some(Resources { io, mut child }) = Arc::into_inner(worker_resources).and_then(OnceLock::into_inner) {
                if let Some(child) = &mut child {
                    let _ = child.kill();
                }
                drop(io);
                if let Some(mut child) = child {
                    #[cfg(target_os = "linux")]
                    let jobs = terminate::remaining_jobs(child.pid());
                    let exit = child.wait();
                    #[cfg(target_os = "linux")]
                    jobs?;
                    exit?;
                }
            }
            Ok(ready)
        })?;
        Ok((Self { resources: Some(resources), signal: Some(signal) }, worker))
    }

    fn finish(&mut self, resources: Option<Resources>) {
        if let Some(slot) = self.resources.take() {
            if let Some(resources) = resources {
                // The owner is the only writer, and a ready slot is signalled only once.
                let _ = slot.set(resources);
            }
            drop(slot);
            // Closing the sender leaves the receiver at EOF even if the worker has not begun
            // waiting. This handoff never writes data to the pipe or waits for capacity.
            self.signal = None;
        }
    }

    fn handoff(mut self, resources: Resources) {
        self.finish(Some(resources));
    }
}

impl Drop for Reaper {
    fn drop(&mut self) {
        self.finish(None);
    }
}

fn wait_for_handoff(mut receiver: PipeReader) -> io::Result<bool> {
    let mut byte = [0];
    loop {
        match receiver.read(&mut byte) {
            Ok(0) => return Ok(true),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mio::unix::SourceFd;
    use mio::{Events, Interest, Poll, Token};
    use std::os::fd::AsRawFd;

    #[test]
    fn a_full_reply_queue_drops_the_whole_reply_and_keeps_painting() -> io::Result<()> {
        let mut grid = Grid::new(20, 3, 0).map_err(io::Error::other)?;
        let mut feed = TerminalFeed::new();
        let mut replies = VecDeque::with_capacity(MAX_PENDING_REPLIES);
        let background = [0x00, 0x88, 0xff];
        let combined = b"abc\x1b[6n\r\nx\x1b]11;?\x1b\\";

        for _ in 0..MAX_PENDING_REPLIES - 1 {
            assert_eq!(advance_output(&mut feed, &mut grid, b"\x1b[5n", background, |reply| push_reply(&mut replies, reply)), 0);
        }
        let dropped = advance_output(&mut feed, &mut grid, combined, background, |reply| push_reply(&mut replies, reply));
        assert_eq!(dropped, 1);
        assert_eq!(replies.back().map(Reply::bytes), Some(b"\x1b[1;4R".as_slice()));
        assert_eq!(grid.cell(1, 0), Some(Cell::Single('x')));
        replies.clear();

        let dropped = advance_output(&mut feed, &mut grid, b"\x1b]11;?\x1b\\", background, |reply| push_reply(&mut replies, reply));
        assert_eq!(dropped, 0);
        assert_eq!(replies.front().map(Reply::bytes), Some(b"\x1b]11;rgb:0000/8888/ffff\x1b\\".as_slice()));
        Ok(())
    }

    #[test]
    fn slow_program_resolution_stays_off_the_owner_thread() -> Result<(), Box<dyn std::error::Error>> {
        let id = "40fd6499-7058-4776-99fe-bc11ec342166".parse::<SessionId>()?;
        let (worker, started) = mpsc::sync_channel(1);
        let (release, allow_resolution) = mpsc::sync_channel(1);
        let owner = thread::current().id();
        let size = ScreenSize { columns: 80, rows: 24 };
        let mut pending = InProcessSession::begin_launch(id, size, 0, Path::new("unused-pty-helper"), SessionOptions::default(), move || {
            let resolver = thread::current().id();
            let _ = worker.try_send(resolver);
            if resolver != owner {
                let _ = allow_resolution.recv();
            }
            Spawn::new(craft_pty::FALLBACK_SHELL)
        })?;

        assert_ne!(started.recv()?, owner);
        assert!(pending.try_take()?.is_none());
        release.try_send(())?;
        Ok(())
    }

    #[test]
    fn a_delayed_reaper_observes_handoff_after_the_owner_drops() -> Result<(), Box<dyn std::error::Error>> {
        let (worker, entered_poll) = mpsc::sync_channel(1);
        let (release, allow_poll) = mpsc::sync_channel(1);
        let (reaper, reaper_worker) = Reaper::start_worker(move |receiver| {
            worker.try_send(()).map_err(io::Error::other)?;
            allow_poll.recv().map_err(io::Error::other)?;
            // Register after the owner has gone, so an edge that can be lost is insufficient.
            let mut poll = Poll::new()?;
            let fd = receiver.as_raw_fd();
            poll.registry().register(&mut SourceFd(&fd), Token(0), Interest::READABLE)?;
            let mut events = Events::with_capacity(1);
            poll.poll(&mut events, Some(Duration::ZERO))?;
            Ok(events.iter().any(|event| event.token() == Token(0)))
        })?;

        entered_poll.recv()?;
        drop(reaper);
        release.try_send(())?;
        assert!(reaper_worker.join().map_err(|_| io::Error::other("reaper worker panicked"))??);
        Ok(())
    }
}
