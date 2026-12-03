//! Integration tests of `craft-pty`: real programs on real PTYs, through the public API.

// The helpers in `support` are test code too (clippy.toml allows these in tests).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod input;
mod paste;

#[cfg(unix)]
mod io_loop;
#[cfg(unix)]
mod spawn;
#[cfg(unix)]
mod support;
