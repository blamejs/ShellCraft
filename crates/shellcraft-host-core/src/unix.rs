use std::ffi::OsStr;
use std::io::{self, PipeReader, PipeWriter, Read};
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use craft_pty::{Child, Output, PtyLoop, PtySize, Spawn};
use craft_term_grid::{Cell, Grid, GridError, TerminalFeed, TerminalModel};
use shellcraft_model::{SessionEvent, SessionLifecycle};
use shellcraft_proto::session::{
    InputRejected, ScreenCell, ScreenPosition, ScreenSize, SessionEnd, SessionId, SessionPhase, SessionProgress, TerminalSession,
};

#[cfg(target_os = "linux")]
mod terminate;

const BURST_BYTES: usize = 64 * 1024;
const INPUT_BYTES: usize = 64 * 1024;
const EXIT_CHECK_INTERVAL: Duration = Duration::from_millis(10);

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
}

impl InProcessSession {
    /// The live PTY descriptor for host transports that multiplex terminal and client readiness.
    pub fn pty_source(&self) -> Option<BorrowedFd<'_>> {
        self.io.as_ref().filter(|io| !io.is_closed()).map(|io| io.pty().as_fd())
    }

    /// Whether the poller should watch the PTY for writable input capacity.
    pub fn has_pending_input(&mut self) -> bool {
        self.io.as_mut().is_some_and(|io| !io.is_input_closed() && !io.input().is_empty())
    }

    /// Starts the user's login shell through the packaged PTY helper at an absolute path.
    ///
    /// The startup worker owns the launch while the caller can continue polling existing sessions.
    pub fn login_shell(id: SessionId, size: ScreenSize, history: usize, cwd: Option<&Path>, helper: &Path) -> io::Result<PendingSession> {
        let cwd = cwd.map(Path::to_path_buf);
        Self::begin_launch(id, size, history, helper, move || {
            let spawn = Spawn::login_shell();
            match cwd {
                Some(directory) => spawn.current_dir(directory),
                None => spawn,
            }
        })
    }

    /// Starts a locally configured program with the same PTY and screen dimensions.
    pub fn launch(id: SessionId, size: ScreenSize, history: usize, spawn: Spawn, helper: &Path) -> io::Result<PendingSession> {
        Self::begin_launch(id, size, history, helper, || spawn)
    }

    fn begin_launch(
        id: SessionId,
        size: ScreenSize,
        history: usize,
        helper: &Path,
        resolve: impl FnOnce() -> Spawn + Send + 'static,
    ) -> io::Result<PendingSession> {
        if size.rows == 0 || size.columns == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, GridError::Empty));
        }
        let (send, receive) = mpsc::sync_channel(1);
        let helper = PathBuf::from(helper);
        thread::Builder::new().name("shellcraft-terminal-launch".into()).spawn(move || {
            let result = Self::launch_on_worker(id, size, history, resolve(), &helper);
            // A dropped pending handle cancels delivery. A ready session then drops here and
            // its reaper takes responsibility for the child.
            let _ = send.try_send(result);
        })?;
        Ok(PendingSession(Some(receive)))
    }

    fn launch_on_worker(id: SessionId, size: ScreenSize, history: usize, spawn: Spawn, helper: &Path) -> io::Result<Self> {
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
        let turn = io.turn(&mut self.output, Some(wait))?;
        let bytes_read = match turn.output {
            Output::Data(count) => {
                self.feed.advance(&mut self.grid, &self.output[..count]);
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
        Ok(SessionProgress { bytes_read, bytes_written: turn.written, input_line_overflow: turn.line_overflow, output_closed })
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
    fn slow_program_resolution_stays_off_the_owner_thread() -> Result<(), Box<dyn std::error::Error>> {
        let id = "40fd6499-7058-4776-99fe-bc11ec342166".parse::<SessionId>()?;
        let (worker, started) = mpsc::sync_channel(1);
        let (release, allow_resolution) = mpsc::sync_channel(1);
        let owner = thread::current().id();
        let size = ScreenSize { columns: 80, rows: 24 };
        let mut pending = InProcessSession::begin_launch(id, size, 0, Path::new("unused-pty-helper"), move || {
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
