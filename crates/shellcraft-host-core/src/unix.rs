use std::io;
use std::path::Path;
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread;
use std::time::Duration;

use craft_pty::{Child, Output, PtyLoop, PtySize, Spawn};
use craft_term_grid::{Cell, Grid, GridError, TerminalFeed, TerminalModel};
use shellcraft_model::{SessionEvent, SessionLifecycle};
use shellcraft_proto::session::{
    InputRejected, ScreenCell, ScreenPosition, ScreenSize, SessionEnd, SessionId, SessionPhase, SessionProgress, TerminalSession,
};

const BURST_BYTES: usize = 64 * 1024;
const INPUT_BYTES: usize = 64 * 1024;

/// A fixed-size local shell with one owner, running independently of the window.
pub struct InProcessSession {
    io: PtyLoop,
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
    /// Launch and teardown belong on the host thread. Polling the session is nonblocking.
    pub fn login_shell(id: SessionId, size: ScreenSize, history: usize, cwd: Option<&Path>, helper: &Path) -> io::Result<Self> {
        let mut spawn = Spawn::login_shell();
        if let Some(directory) = cwd {
            spawn = spawn.current_dir(directory);
        }
        Self::launch(id, size, history, spawn, helper)
    }

    /// Starts a locally configured program with the same PTY and screen dimensions.
    pub fn launch(id: SessionId, size: ScreenSize, history: usize, spawn: Spawn, helper: &Path) -> io::Result<Self> {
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
                reaper.handoff(child);
                return Err(error);
            }
        };
        let mut lifecycle = SessionLifecycle::new(id);
        let _ = lifecycle.apply(SessionEvent::HostStarted);
        Ok(Self { io, child: Some(child), reaper: Some(reaper), lifecycle, size, grid, feed: TerminalFeed::new(), output })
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
        self.grid.cell(row, column).map(|cell| match cell {
            Cell::Blank => ScreenCell::Blank,
            Cell::Single(c) => ScreenCell::Single(c),
            Cell::Wide(c) => ScreenCell::Wide(c),
            Cell::Continuation => ScreenCell::Continuation,
        })
    }

    fn row_wrapped(&self, row: usize) -> Option<bool> {
        self.grid.row_wrapped(row)
    }

    fn changed_rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.grid.changed_rows()
    }

    fn clear_row_damage(&mut self) {
        self.grid.clear_row_damage();
    }

    fn queue_input(&mut self, bytes: &[u8]) -> Result<(), InputRejected> {
        if self.io.is_closed() || self.child.is_none() {
            return Err(InputRejected::Closed);
        }
        if bytes.len() > INPUT_BYTES {
            return Err(InputRejected::TooLarge { limit: INPUT_BYTES });
        }
        self.io.input().try_push(bytes).map_err(|_| InputRejected::Full)
    }

    fn poll(&mut self) -> io::Result<SessionProgress> {
        let turn = self.io.turn(&mut self.output, Some(Duration::ZERO))?;
        let bytes_read = match turn.output {
            Output::Data(count) => {
                self.feed.advance(&mut self.grid, &self.output[..count]);
                count
            }
            Output::None | Output::Closed => 0,
        };
        // A descendant can keep the terminal open after the shell exits. Reap the shell
        // independently and continue to expose output through subsequent turns.
        if let Some(child) = &mut self.child
            && let Some(status) = child.try_wait()?
        {
            self.child = None;
            self.reaper = None;
            let _ = self.lifecycle.apply(SessionEvent::Ended(SessionEnd::ProcessExited { code: status.code() }));
        }
        Ok(SessionProgress { bytes_read, bytes_written: turn.written, input_line_overflow: turn.line_overflow, output_closed: self.io.is_closed() })
    }
}

impl Drop for InProcessSession {
    fn drop(&mut self) {
        if let (Some(child), Some(reaper)) = (self.child.take(), self.reaper.take()) {
            reaper.handoff(child);
        }
    }
}

/// Sleeps until the owner transfers its one child or closes the sender after reaping it.
struct Reaper(SyncSender<Child>);

impl Reaper {
    fn start() -> io::Result<Self> {
        let (send, receive) = mpsc::sync_channel::<Child>(1);
        thread::Builder::new().name("shellcraft-terminal-reaper".into()).spawn(move || {
            if let Ok(mut child) = receive.recv() {
                let _ = child.kill();
                let _ = child.wait();
            }
        })?;
        Ok(Self(send))
    }

    fn handoff(self, child: Child) {
        // A single owner can transfer only once. If the worker exited unexpectedly, signal
        // the child and attempt a nonblocking reap on the owner as a fallback.
        if let Err(TrySendError::Full(mut child) | TrySendError::Disconnected(mut child)) = self.0.try_send(child) {
            let _ = child.kill();
            let _ = child.try_wait();
        }
    }
}
