use std::io;
use std::path::Path;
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
    child: Child,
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
        let initial_size = PtySize { rows: size.rows, cols: size.columns, pixel_width: 0, pixel_height: 0 };
        let (pty, mut child) = spawn.size(initial_size).spawn(helper)?;
        let io = match PtyLoop::new(pty, INPUT_BYTES) {
            Ok(io) => io,
            Err(error) => {
                stop_and_reap(&mut child);
                return Err(error);
            }
        };
        let mut lifecycle = SessionLifecycle::new(id);
        let _ = lifecycle.apply(SessionEvent::HostStarted);
        Ok(Self { io, child, lifecycle, size, grid, feed: TerminalFeed::new(), output })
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
        if self.io.is_closed() {
            return Err(InputRejected::Closed);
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
        // Closing the terminal and the child becoming waitable can happen in different turns.
        if self.io.is_closed()
            && self.lifecycle.phase() == SessionPhase::Live
            && let Some(status) = self.child.try_wait()?
        {
            let _ = self.lifecycle.apply(SessionEvent::Ended(SessionEnd::ProcessExited { code: status.code() }));
        }
        Ok(SessionProgress { bytes_read, bytes_written: turn.written, input_line_overflow: turn.line_overflow })
    }
}

impl Drop for InProcessSession {
    fn drop(&mut self) {
        if self.lifecycle.phase() == SessionPhase::Live {
            stop_and_reap(&mut self.child);
        }
    }
}

fn stop_and_reap(child: &mut Child) {
    if child.kill().is_ok() {
        let _ = child.wait();
    } else {
        let _ = child.try_wait();
    }
}
