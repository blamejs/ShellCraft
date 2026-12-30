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
//!   process the program started in it. Windows assigns the program to the job before it runs.
//!   An output pipe can remain open after the program exits if a process outside the group or job
//!   holds its writer. The supervisor allows two seconds to drain it, then stops pending output
//!   reads on Unix and Windows and returns with [`Output::streams_closed`] false. A callback
//!   already running may continue until it returns. No further output is captured.
//!
//! On Unix nothing else in the app may reap the programs this crate starts: no `SIGCHLD` set to
//! `SIG_IGN` or with `SA_NOCLDWAIT`, and no `waitpid(-1)` loop. The process id of the program, which
//! is also the id of its group, stays reserved only until the program is reaped. If something else
//! reaps it first, the run can end in [`ErrorKind::Wait`].
//!
//! [`read_capped`] reads a whole regular file with a size limit, and [`which`] finds a program on
//! `PATH` without running anything.
//!
//! # Thread model and costs
//!
//! [`Command::spawn`] starts the program synchronously. Each run then has one supervisor thread
//! and one reader thread per output stream. Nonempty [`Stdin::Bytes`] starts a writer thread.
//! Empty input closes the pipe directly. A reader waits for its own pipe or for capture to stop.
//! The supervisor waits on a channel that the readers and [`RunningProcess::kill`] write to, with
//! a timeout of at most 25 ms between checks
//! of the exit status, the cancel token and the deadlines. [`Command::run`] and
//! [`RunningProcess::wait`] keep the caller waiting until the result is ready. To keep a UI
//! responsive, call [`Command::spawn`] on a worker and poll [`RunningProcess::try_result`] on the
//! UI thread after receiving the handle.
//!
//! A run costs one process start, three or four thread starts and one 64 KiB read buffer per
//! stream. Each read appends to its stream's buffer under an uncontended lock, and a line callback
//! is called once per line from the reader thread. Nothing in this crate is meant for a hot path.

pub mod cancel;
mod capture;
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub mod fuzzing;
mod input_pipe;
mod output_pipe;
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
