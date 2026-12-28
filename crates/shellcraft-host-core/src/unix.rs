use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use craft_pty::{Child, Output, PtyLoop, PtySize, Spawn};
use craft_term_grid::{Cell, Grid, GridError, TerminalFeed, TerminalModel};
use mio::{Events, Poll, Token, Waker};
use shellcraft_model::{SessionEvent, SessionLifecycle};
use shellcraft_proto::session::{
    InputRejected, ScreenCell, ScreenPosition, ScreenSize, SessionEnd, SessionId, SessionPhase, SessionProgress, TerminalSession,
};

const BURST_BYTES: usize = 64 * 1024;
const INPUT_BYTES: usize = 64 * 1024;

/// A launch waiting for the native startup worker to finish.
pub struct PendingSession(Option<Receiver<io::Result<InProcessSession>>>);

impl PendingSession {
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
    lifecycle: SessionLifecycle,
    size: ScreenSize,
    grid: Grid,
    feed: TerminalFeed,
    output: Box<[u8]>,
}

impl InProcessSession {
    /// Starts the user's login shell through the packaged PTY helper at an absolute path.
    ///
    /// The startup worker owns the launch while the caller can continue polling existing sessions.
    pub fn login_shell(id: SessionId, size: ScreenSize, history: usize, cwd: Option<&Path>, helper: &Path) -> io::Result<PendingSession> {
        let cwd = cwd.map(Path::to_path_buf);
        Self::begin_launch(id, size, history, helper, move || {
            let spawn = Spawn::login_shell().env("TERM", "dumb").env_remove("COLORTERM");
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
        let reaper = Reaper::start()?;
        let initial_size = PtySize { rows: size.rows, cols: size.columns, pixel_width: 0, pixel_height: 0 };
        let (pty, child) = spawn.size(initial_size).spawn(helper)?;
        let io = match PtyLoop::new(pty, INPUT_BYTES) {
            Ok(io) => io,
            Err(error) => {
                reaper.handoff(Resources { io: None, child: Some(child) });
                return Err(error);
            }
        };
        let mut lifecycle = SessionLifecycle::new(id);
        let _ = lifecycle.apply(SessionEvent::HostStarted);
        Ok(Self { io: Some(io), child: Some(child), reaper: Some(reaper), lifecycle, size, grid, feed: TerminalFeed::new(), output })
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
        if io.is_closed() || self.child.is_none() {
            return Err(InputRejected::Closed);
        }
        if bytes.len() > INPUT_BYTES {
            return Err(InputRejected::TooLarge { limit: INPUT_BYTES });
        }
        io.input().try_push(bytes).map_err(|_| InputRejected::Full)
    }

    fn poll(&mut self) -> io::Result<SessionProgress> {
        let Some(io) = &mut self.io else { return Ok(SessionProgress { output_closed: true, ..SessionProgress::default() }) };
        // A descendant can keep the terminal open after the shell exits. Reap the shell
        // independently. Then discard unsent input and keep reading terminal output.
        if let Some(child) = &mut self.child
            && let Some(status) = child.try_wait()?
        {
            self.child = None;
            io.input().clear();
            let _ = self.lifecycle.apply(SessionEvent::Ended(SessionEnd::ProcessExited { code: status.code() }));
        }
        let turn = io.turn(&mut self.output, Some(Duration::ZERO))?;
        let bytes_read = match turn.output {
            Output::Data(count) => {
                self.feed.advance(&mut self.grid, &self.output[..count]);
                count
            }
            Output::None | Output::Closed => 0,
        };
        let output_closed = io.is_closed();
        if output_closed && self.child.is_none() {
            self.finish_resources();
        }
        Ok(SessionProgress { bytes_read, bytes_written: turn.written, input_line_overflow: turn.line_overflow, output_closed })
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
    finished: Arc<AtomicBool>,
    wake: Option<Arc<Waker>>,
}

impl Reaper {
    fn start() -> io::Result<Self> {
        let (reaper, worker) = Self::start_worker(|| {}, None)?;
        drop(worker);
        Ok(reaper)
    }

    fn start_worker(before_first_poll: impl FnOnce() + Send + 'static, wait: Option<Duration>) -> io::Result<(Self, thread::JoinHandle<bool>)> {
        let resources = Arc::new(OnceLock::<Resources>::new());
        let worker_resources = Arc::clone(&resources);
        let mut poll = Poll::new()?;
        let wake = Arc::new(Waker::new(poll.registry(), Token(0))?);
        let finished = Arc::new(AtomicBool::new(false));
        let worker_finished = Arc::clone(&finished);
        let worker_wake = Arc::clone(&wake);
        let mut events = Events::with_capacity(1);
        let worker = thread::Builder::new().name("shellcraft-terminal-reaper".into()).spawn(move || {
            let mut saw_wake = false;
            if !worker_finished.load(Ordering::Acquire) {
                before_first_poll();
                loop {
                    match poll.poll(&mut events, wait) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => return false,
                    }
                    saw_wake = events.iter().any(|event| event.token() == Token(0));
                    if worker_finished.load(Ordering::Acquire) || wait.is_some() {
                        break;
                    }
                }
            }
            // The descriptor must stay registered until the worker consumes the wakeup.
            drop(poll);
            drop(worker_wake);
            if let Some(Resources { io, mut child }) = Arc::into_inner(worker_resources).and_then(OnceLock::into_inner) {
                if let Some(child) = &mut child {
                    let _ = child.kill();
                }
                drop(io);
                if let Some(mut child) = child {
                    let _ = child.wait();
                }
            }
            saw_wake
        })?;
        Ok((Self { resources: Some(resources), finished, wake: Some(wake) }, worker))
    }

    fn finish(&mut self, resources: Option<Resources>) {
        if let (Some(slot), Some(wake)) = (self.resources.take(), self.wake.take()) {
            if let Some(resources) = resources {
                // The owner is the only writer, and a ready slot is signalled only once.
                let _ = slot.set(resources);
            }
            drop(slot);
            self.finished.store(true, Ordering::Release);
            let _ = wake.wake();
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn dropping_the_owner_wakes_a_delayed_reaper() -> Result<(), Box<dyn std::error::Error>> {
        let (worker, entered_poll) = mpsc::sync_channel(1);
        let (release, allow_poll) = mpsc::sync_channel(1);
        let (reaper, reaper_worker) = Reaper::start_worker(
            move || {
                let _ = worker.try_send(());
                let _ = allow_poll.recv();
            },
            Some(Duration::ZERO),
        )?;
        let wake = Arc::downgrade(reaper.wake.as_ref().ok_or_else(|| io::Error::other("missing reaper waker"))?);

        entered_poll.recv()?;
        drop(reaper);
        assert!(wake.upgrade().is_some());
        release.try_send(())?;
        assert!(reaper_worker.join().map_err(|_| io::Error::other("reaper worker panicked"))?);
        assert!(wake.upgrade().is_none());
        Ok(())
    }
}
