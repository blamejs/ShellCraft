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
//! [`InputBuffer`] and [`paste`] build on every platform. The PTY types are Unix only for now.

pub mod input;
pub mod paste;

#[cfg(unix)]
mod unix;

pub use input::{Full, InputBuffer};
#[cfg(unix)]
pub use unix::io_loop::{LoopWaker, Output, PtyLoop, ReplyWrite, TerminalReply, Turn};
#[cfg(unix)]
pub use unix::pty::{ForegroundGroup, Pty, PtySize, ReadResult, TermMode, WriteResult};
#[cfg(unix)]
pub use unix::spawn::{Child, FALLBACK_SHELL, ObservedExit, Spawn, login_shell, shell_from};
