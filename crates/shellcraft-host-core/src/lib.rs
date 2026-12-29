//! One native, in-process terminal session behind the ShellCraft session interface.
//!
//! The native owner keeps the PTY, parser, process lifetime and screen. Startup and child teardown
//! run on workers so the owner can keep polling active sessions.

#[cfg(unix)]
mod reply;
#[cfg(unix)]
mod unix;

#[cfg(unix)]
pub use unix::{InProcessSession, PendingSession, SessionOptions};

#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use windows::{PendingWindowsSession, WindowsCommand, WindowsSession};
