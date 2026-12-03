# craft-process

Owned child processes for desktop apps: every program runs with a deadline, its output is
captured up to a cap, and whatever it started is stopped with it.

```rust
use std::time::Duration;
use craft_process::{Command, End};

let out = Command::new("git").arg("--version").timeout(Duration::from_secs(5)).run()?;
if let End::Exited(status) = out.end {
    println!("{status}: {}", out.stdout.text());
}
# Ok::<(), craft_process::Error>(())
```

## What it does

- `Command` starts a program with stdin set to the null device, to bytes the caller gives
  (`Stdin::Bytes`), or to a pipe the caller writes to (`Stdin::Piped`). stdin is never inherited.
- Every run has a wall-clock deadline (2 minutes unless `timeout` sets another) and, with
  `idle_timeout`, an idle deadline: the run stops when the program writes nothing for that long.
  A `CancelToken`, `RunningProcess::kill` and dropping the `RunningProcess` stop it too.
  `Output::end` says how the run ended: `Exited`, `TimedOut`, `Idle`, `Canceled` or `Killed`.
- stdout and stderr are read on their own threads into capped buffers (16 MiB and 1 MiB unless
  set). Past its cap a stream keeps counting its bytes and keeps its last bytes, at most 16 KiB,
  in `Stream::tail`. `on_stdout_line` and `on_stderr_line` get each line as it arrives; a line
  longer than `max_line` (1 MiB unless set) arrives in pieces.
- On Unix the program leads a new process group, and on Windows it runs in a Job Object that
  kills its processes when it closes. When the run ends, for any reason, the whole group or job
  is killed, so a background process the program started cannot outlive the run or hold its
  pipes open. On Windows, a process the program starts in the moment before it is added to the
  job is not in the job.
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

`Command::spawn` returns at once. Each run has one supervisor thread, one reader thread per output
stream, and, for `Stdin::Bytes`, one writer thread that ends when the bytes are written. A reader
blocks only on its own pipe. The supervisor waits on a channel that the readers and
`RunningProcess::kill` write to, with a timeout of at most 25 ms between checks of the exit
status, the cancel token and the deadlines, so a kill takes effect at once and an exit, a cancel
or a deadline within 25 ms. After the run ends, the supervisor waits at most 5 s for a killed
program to be gone and at most 2 s for the output pipes to close. A program still running after
the 5 s grace is reaped on a thread of its own once it exits, if that thread can be started; the
result does not wait for it. `Output::streams_closed` says whether the output pipes closed.

`Command::run` and `RunningProcess::wait` block the calling thread until the run ends. On a UI
thread, call `spawn` and poll `RunningProcess::try_result` instead.

A run costs one process start, three or four thread starts and one 64 KiB read buffer per stream.
Each read appends to its stream's buffer under an uncontended lock. The crate is not meant for a
hot path.

`cargo bench -p craft-process` (Unix) prints the time of one run of `true` and the capture
throughput of 64 MiB through `cat`.

## Platforms

Linux, macOS and the other Unix systems use `rustix`, and Windows uses `win32job`. On other
targets only the program itself is stopped, and on `wasm32-unknown-unknown` the standard library
cannot start a program at all.

## License

MIT OR Apache-2.0.
