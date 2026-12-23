//! Owned child processes: every program runs with a deadline, its output is captured up to a cap,
//! and whatever it started is stopped with it.
//!
//! ```no_run
//! use std::time::Duration;
//! use craft_process::{Command, End};
//!
//! let out = Command::new("git").arg("--version").timeout(Duration::from_secs(5)).run()?;
//! if let End::Exited(status) = out.end {
//!     println!("{status}: {}", out.stdout.text());
//! }
//! # Ok::<(), craft_process::Error>(())
//! ```
//!
//! What a [`Command`] run guarantees:
//!
//! - stdin is the null device, bytes the caller gave, or a pipe the caller writes to; it is never
//!   inherited. A program that opens the terminal itself (`/dev/tty` on Unix) can still wait at a
//!   prompt there, until a deadline stops it.
//! - A wall-clock deadline always applies ([`DEFAULT_TIMEOUT`] unless set), and an idle deadline
//!   (no output for that long) when set. A [`CancelToken`] or [`RunningProcess::kill`] stops the
//!   run at any time, and dropping the [`RunningProcess`] stops it too.
//! - stdout and stderr are read on their own threads into capped buffers, so a pipe never fills
//!   and the memory a run takes is bounded: past its cap a stream keeps counting and keeps its last
//!   bytes (at most 16 KiB).
//! - The program starts in a new process group on Unix and in a Job Object on Windows. When the
//!   run ends, for any reason, the whole group or job is killed, along with every background
//!   process the program started in it. Two kinds of process are outside it and can outlive the
//!   run and hold its pipes open: on Unix, one that leaves the group (with `setsid` or `setpgid`);
//!   on Windows, one the program starts in the moment before it is added to the job, and any
//!   process started by a program that exits before it can be added (the run then has no job).
//!   [`Output::streams_closed`] says whether the pipes closed; output that arrives after the
//!   result is discarded. The reader thread of such a pipe stays blocked until data arrives or the
//!   last process holding the pipe closes it.
//!
//! On Unix nothing else in the app may reap the programs this crate starts: no `SIGCHLD` set to
//! `SIG_IGN` or with `SA_NOCLDWAIT`, and no `waitpid(-1)` loop. The process id of the program, which
//! is also the id of its group, stays reserved only until the program is reaped. If something else
//! reaps it first, the run can end in [`ErrorKind::Wait`], and when the group is empty and the system
//! has given its id to a new group, the kill at the end of the run signals that group.
//!
//! [`read_capped`] reads a whole regular file with a size limit, and [`which`] finds a program on
//! `PATH` without running anything.
//!
//! # Thread model and costs
//!
//! [`Command::spawn`] returns at once. Each run then has one supervisor thread, one reader thread
//! per output stream, and, for [`Stdin::Bytes`], one writer thread that ends when the bytes are
//! written. A reader blocks only on its own pipe. The supervisor waits on a channel that the
//! readers and [`RunningProcess::kill`] write to, with a timeout of at most 25 ms between checks
//! of the exit status, the cancel token and the deadlines. [`Command::run`] and
//! [`RunningProcess::wait`] block the calling thread until the run ends: never call them on a UI
//! thread; poll [`RunningProcess::try_result`] there instead.
//!
//! A run costs one process start, three or four thread starts and one 64 KiB read buffer per
//! stream. Each read appends to its stream's buffer under an uncontended lock, and a line callback
//! is called once per line from the reader thread. Nothing in this crate is meant for a hot path.

pub mod cancel;
mod capture;
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub mod fuzzing;
mod platform;
pub mod process;
pub mod read;
pub mod which;

pub use cancel::CancelToken;
pub use capture::Stream;
pub use process::{
    Command, DEFAULT_MAX_LINE, DEFAULT_STDERR_CAP, DEFAULT_STDOUT_CAP, DEFAULT_TIMEOUT, End, Error, ErrorKind, LineSink, Output, RunningProcess,
    Stdin,
};
pub use read::{ReadError, read_capped};
pub use which::{which, which_in};
