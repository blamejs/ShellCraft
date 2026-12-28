//! Integration tests of `craft-pty`: real programs on real PTYs, through the public API.

// The helpers in `support` are test code too (clippy.toml allows these in tests).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod input;
#[cfg(unix)]
mod launch_settings;
mod paste;

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"))]
mod io_loop;
#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"))]
mod spawn;
#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"))]
mod support;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
