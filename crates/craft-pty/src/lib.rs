//! Pseudo-terminals for desktop apps.
//!
//! On Unix, [`Spawn`] opens a new PTY and starts a program on it, the user's login shell by
//! default, as the leader of a new session with the PTY as its controlling terminal. [`Pty`] is
//! the master side, set to non-blocking; [`Pty::adopt`] takes over a master descriptor received
//! from another process. [`PtyLoop`] runs a non-blocking I/O loop over one master on one thread:
//! it writes queued input from a fixed-capacity [`InputBuffer`], cut into
//! [`paste::chunk_len`] pieces while the terminal is in canonical mode, reads output bursts into
//! the caller's buffer, and tracks the echo and canonical modes.
//!
//! On Windows, the `windows` module provides a ConPTY session with independent input and
//! output handles for the host's pipe workers. [`InputBuffer`] and [`paste`] build on every platform.

pub mod input;
pub mod paste;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
pub mod windows;

pub use input::{Full, InputBuffer};
#[cfg(unix)]
pub use unix::io_loop::{LoopWaker, Output, PtyLoop, ReplyWrite, TerminalReply, Turn};
#[cfg(unix)]
pub use unix::pty::{ForegroundGroup, Pty, ReadResult, TermMode, WriteResult};
#[cfg(unix)]
pub use unix::spawn::{Child, FALLBACK_SHELL, ObservedExit, Spawn, login_shell, shell_from};

/// The size of a terminal in cells and, where available, in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PtySize {
    /// Rows of cells.
    pub rows: u16,
    /// Columns of cells.
    pub cols: u16,
    /// Width in pixels, or 0.
    pub pixel_width: u16,
    /// Height in pixels, or 0.
    pub pixel_height: u16,
}

impl PtySize {
    /// A size of `rows` by `cols` cells with no pixel size.
    pub const fn cells(rows: u16, cols: u16) -> Self {
        Self { rows, cols, pixel_width: 0, pixel_height: 0 }
    }
}

impl Default for PtySize {
    /// 24 rows of 80 columns.
    fn default() -> Self {
        Self::cells(24, 80)
    }
}
