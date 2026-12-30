# craft-process

Owned child processes for desktop apps: every program runs with a deadline, its output is
captured up to a cap, and whatever it started is stopped with it.

```rust
use std::time::Duration;
use craft_process::{Command, End};

fn main() -> Result<(), craft_process::Error> {
    let out = Command::new("git").arg("--version").timeout(Duration::from_secs(5)).run()?;
    if let End::Exited(status) = out.end {
        println!("{status}: {}", out.stdout.text());
    }
    Ok(())
}
```

## What it does

- `Command` starts a program with stdin set to the null device, to bytes the caller gives
  (`Stdin::Bytes`), or to a pipe the caller writes to (`Stdin::Piped`). stdin is never inherited.
  A program that opens the terminal itself (`/dev/tty` on Unix) can still wait at a prompt
  there until a deadline stops it. On Unix and Windows, the supervisor stops the `Stdin::Bytes`
  writer when the run ends, even if another process still holds the read end.
  Writing `Stdin::Bytes` to a program that exits early relies on
  `SIGPIPE` being ignored, as the Rust runtime sets it.
- Every run has a wall-clock deadline (2 minutes unless `timeout` sets another) and, with
  `idle_timeout`, an idle deadline: the run stops when the program writes nothing for that long.
  A `CancelToken`, `RunningProcess::kill` and dropping the `RunningProcess` stop it too.
  A canceled token wakes every run that uses it. `Output::end` says how the run ended: `Exited`,
  `TimedOut`, `Idle`, `Canceled` or `Killed`.
- stdout and stderr are read on their own threads into capped buffers (16 MiB and 1 MiB unless
  set). Past its cap a stream keeps counting its bytes and keeps its last bytes, at most 16 KiB,
  in `Stream::tail`. `on_stdout_line` and `on_stderr_line` get each line as it arrives; a line
  longer than `max_line` (1 MiB unless set) arrives in pieces. A callback runs on its stream's
  reader thread, which reads no more of the stream until the callback returns, so a slow
  callback slows a program that fills the pipe. No callback call is admitted once the result is
  being made, and the result waits for a call admitted before then until the end of the 2 s grace
  for the output pipes. A callback that returns within the grace lets the reader resume capturing
  output. If the grace expires before the reader gets back to the pipe, the unread output is lost.
- On Unix the program leads a new process group, and on Windows it runs in a Job Object that
  kills its processes when it closes. When the run ends, for any reason, the whole group or job
  is killed, along with every background process the program started in it. Windows assigns the
  program to the job before it runs. If another process still holds an output writer, the
  supervisor allows two seconds for the pipe to finish. On Unix and Windows, it then stops
  pending output reads, returns with `Output::streams_closed` false and captures nothing further.
  A callback that was already running may continue until it returns.
- On Unix nothing else in the app may reap the programs this crate starts: no `SIGCHLD` set to
  `SIG_IGN` or with `SA_NOCLDWAIT`, and no `waitpid(-1)` loop. The process id of the program, which
  is also the id of its group, stays reserved only until the program is reaped. If something else
  reaps it first, the run can end in `ErrorKind::Wait`.
- `read_capped` reads a whole regular file with a size limit that applies to the bytes read as
  well as to the size the file reports. It refuses folders, FIFOs, devices and sockets, and on
  Unix it opens the file without blocking.
- `which` and `which_in` find a program on a `PATH`-style list (with `PATHEXT` on Windows)
  without running anything.

A program that fails is an `Output`, not an error. `Error` covers a program that could not be
started (`ErrorKind::NotFound`, `PermissionDenied`, `Start`) and a run that could not be
supervised (`Thread`, `Wait`, `Lost`). Its `Display` text is English for logs; an app that shows
the failure maps `Error::kind` to its own translated text.

## Thread model and costs

`Command::spawn` starts the OS process and sets up supervision on the calling thread. The caller
gets a handle once startup succeeds and can continue while the supervisor tracks the run.
Startup counts toward the wall-clock deadline, which the supervisor begins checking after startup.

Each run has one supervisor thread and one reader thread per output stream. Nonempty
`Stdin::Bytes` starts a writer thread that ends when the bytes are written. Empty input closes
the pipe directly. The supervisor waits on a channel that the readers and `RunningProcess::kill`
write to. Its waits last at most 25 ms between checks of the exit status, the cancel token and the
deadlines. After the run ends, the supervisor waits
at most 5 s for a killed program to be gone and at most 2 s for the output pipes to close. A
program still running after the 5 s grace is reaped on a thread of its own once it exits, and the
result does not wait for it; when no thread can be started, the supervisor waits for the killed
program itself. `Output::streams_closed` says whether the output pipes closed.

`Command::run` and `RunningProcess::wait` keep the caller waiting until the result is ready.
For a responsive UI, call `Command::spawn` on a worker and transfer the resulting handle to the
UI thread. The UI can poll `RunningProcess::try_result` while remaining responsive.

A run costs one process start, three or four thread starts and one 64 KiB read buffer per stream.
Each read appends to its stream's buffer under an uncontended lock. The crate is not meant for a
hot path.

`cargo bench -p craft-process` prints the time of one run of `true` and the capture throughput
of 64 MiB through `cat` on Unix. On Windows it reports mean launch and completion for its own
short-lived fixture, and checks all 64 MiB of a capture workload after the child signals that
it is ready. The Windows platform suite (`cargo xtask bench --platform`) includes this target.
With `--bench process -- --quick`, Windows runs 20 launches and captures 8 MiB.

The line splitter and the capped buffer have a hostile-input sweep in the unit tests and a
cargo-fuzz target, `lines`, in `fuzz/`: run `cargo +nightly fuzz run lines` from
`crates/craft-process`.

## Platforms

Linux, macOS, FreeBSD, NetBSD and illumos use `rustix`. Windows uses `process-wrap` for job
ownership and Compio for interruptible output reads. The crate
does not build on OpenBSD, Redox or Cygwin, where `rustix` has no `waitid`. On other targets only
the program itself is stopped, and on `wasm32-unknown-unknown` the standard library cannot start
a program at all.

## License

MIT OR Apache-2.0.
