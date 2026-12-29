# craft-pty

Pseudo-terminals for desktop apps: start the user's login shell on a new PTY, read and write it
without blocking, and paste into it in pieces the terminal's line buffer can take.

```rust
use craft_pty::{Output, PtyLoop, PtySize, Spawn};
use std::path::Path;

let helper = Path::new("/path/to/installed/craft-pty-helper");
let (pty, mut child) = Spawn::login_shell().size(PtySize::cells(24, 80)).spawn(helper)?;
let mut io = PtyLoop::new(pty, 64 * 1024)?;
io.input().try_push(b"echo hello\n").ok();
let mut buf = [0u8; 64 * 1024];
loop {
    let turn = io.turn(&mut buf, None)?;
    match turn.output {
        Output::Data(n) => { /* hand buf[..n] to the parser */ let _ = &buf[..n]; }
        Output::Closed => break,
        Output::None => {}
    }
}
child.wait()?;
# Ok::<(), std::io::Error>(())
```

## What it does

- `Spawn` opens a new PTY with close-on-exec set, then sets its size. The app supplies an absolute
  path to its packaged `craft-pty-helper` binary. The helper starts a session, sets the terminal
  as its controlling terminal, then launches the requested program in place.
  The terminal's line discipline then sends `SIGINT` for Ctrl+C and `SIGHUP` on hangup to the
  program and its jobs. `Spawn::login_shell` uses `SHELL` if it names an absolute path to an
  executable file. It falls back to `/system/bin/sh` on Android and `/bin/sh` elsewhere.
  A login shell gets `-` before its name in `argv[0]`. The helper applies configured environment
  changes only to the requested program.
  The parent keeps only the master. Run `Spawn` away from the UI thread because it waits for the
  helper's launch result. Startup has a 10-second deadline, which an app can change with
  `launch_timeout`. If the deadline passes, the launch worker finishes any pending cleanup.
- `Pty` is the master side, set to non-blocking and close-on-exec. `read` and `write` make one
  system call and report `WouldBlock` and `Closed` as results instead of errors; `read` fails
  with `InvalidInput` on an empty buffer. `resize` sets
  the size, and `mode` reads the echo and canonical modes from the terminal attributes;
  `TermMode::hides_input` is true for echo off with canonical mode on, the state a password
  prompt sets. `Pty::adopt` takes over a master descriptor received from another process, for
  example over `SCM_RIGHTS`, and refuses a descriptor that is not a PTY master.
- `PtyLoop` runs a non-blocking I/O loop over one master on one thread, on epoll (Linux) or
  kqueue (macOS and the BSDs) through `mio`. Each `turn` waits for the master or the loop's
  `LoopWaker`, writes at most one piece of queued input and reads at most one burst into the
  caller's buffer; a turn given an empty buffer reads nothing. `pause_output` stops reading while
  the consumer is full, so the program's writes wait in the kernel instead of being dropped;
  while it is on, `Turn::output_waiting` is true once the master has reported output.
- `InputBuffer` is a byte ring with a fixed capacity. `try_push` queues all of its input or
  none, and `push_partial` queues what fits and says how much.
- `paste::chunk_len` cuts pending input into pieces of at most 512 bytes (`CANON_CHUNK`) that end
  at a line feed or carriage return where the input has one, and never inside a UTF-8 sequence.
  `PtyLoop` writes in these pieces while the terminal is in canonical mode, because the canonical
  line buffer holds `CANON_LINE_MAX` bytes: 1,024 on macOS and the BSDs, 4,096 on Linux. A single
  line longer than that still loses its excess bytes in canonical mode. The turn that reaches
  the limit sets `Turn::line_overflow`, while the write still reports excess bytes as taken.
  The count stays at the limit until line editing shortens or resets it. NL, `VEOL` and `VEOF`
  end the line. `VEOL2` ends it only with `IEXTEN` on. `VKILL` clears the line, and `VERASE`
  removes one byte. With `IXON` on, `VSTART` and `VSTOP` leave the count unchanged. With `ISIG`
  on, signal characters clear the line with `NOFLSH` off and leave the count unchanged with
  `NOFLSH` on. The count applies `ISTRIP` first, stripping each
  received byte to seven bits, then compares flow-control and signal characters, then maps CR
  and NL, then compares end, kill and erase characters. `IGNCR` drops CR. Otherwise, `ICRNL`
  maps received CR to NL. `INLCR` maps received NL to CR without applying `ICRNL` again.
  Unmapped CR counts as a byte unless the terminal sets it as a control character. `VWERASE`,
  `VLNEXT`, `VREPRINT` and `IUTF8` multibyte erase are counted byte by byte, so the count can
  exceed the driver's, and `line_overflow` can then be reported for a line the driver still
  holds.

`InputBuffer` and `paste` build on every platform. Launching a program in a PTY is supported
on Linux, Android, macOS, and FreeBSD systems that provide `ptsname_r`.

On Windows, `windows::ConPty` uses the native system pseudoconsole through `conpty-oxide`.
Each session starts with a fresh cursor. The host answers cursor queries it receives from the
program. Run each synchronous pipe on its own worker and keep the output worker draining while
the host resizes or closes the console. The session handle can resize the console, check the
attached child's exit status, or stop the processes in its job.

## Threads and cost

`PtyLoop` belongs to one thread, and `LoopWaker` can be cloned to any thread. A turn makes one
poll call, at most one `write` and one `read`, one `tcgetattr` before each write and after each
read that returned data, and in canonical mode one bit test for each written byte (at most 512).
It does not allocate and takes no lock; the event list, the input buffer and the waker are
allocated when the loop is made. An idle loop makes no system call until an event arrives.
`InputBuffer` allocates its storage once, and `chunk_len` reads at most 512 bytes and does not
allocate.

`cargo bench -p craft-pty` prints the throughput of `chunk_len` and `InputBuffer`, the mean
round trip of one key press through `cat`, and the throughput of 64 MiB through `cat`.
On Windows it measures input round trips and the throughput of 64 MiB of console output through
ConPTY. It reports observed console bytes and verifies every complete output row. With --quick,
the output workload is 8 MiB.
Use `cargo bench -p craft-pty --bench pty -- --quick` for shorter workloads.

## License

MIT OR Apache-2.0.
