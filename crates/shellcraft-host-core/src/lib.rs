//! One native, in-process terminal session behind the ShellCraft session interface.
//!
//! The native owner keeps the PTY, parser, process lifetime and screen. The program must set up
//! and tear down this owner away from its UI event loop.

#[cfg(unix)]
mod unix;

#[cfg(unix)]
pub use unix::InProcessSession;
