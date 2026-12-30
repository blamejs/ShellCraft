# ShellCraft terminal session host

`InProcessSession` runs one local Unix terminal program behind `shellcraft-proto`'s
`TerminalSession` interface. The owner passes input through a bounded queue, polls one PTY turn,
and reads visible screen changes and bounded scrollback. The shell's exit status and the end of
terminal output are independent. The client can keep polling to draw remaining output after the
shell exits.

Starting a program gives the caller a pending handle. Its worker invokes the packaged
`craft-pty-helper` at the caller's absolute path, while the owner continues servicing existing
sessions. Teardown hands the PTY and any unreaped child to the cleanup worker.
One protocol poll is nonblocking and allocation-free. A host worker can also wait for PTY
activity with a finite deadline through `InProcessSession::poll_for`. The first host supports a
fixed screen size on the Unix platforms supported by `craft-pty`. Programs default to `TERM=dumb`
for the plain-text screen and basic editing controls. Explicit launch overrides are preserved.

The host replies to status, cursor and default background queries as the program writes them.
Attach code can update the retained background through `set_background_color`. The plain-text grid
withholds a device attributes identity until it supports the corresponding device behavior.
The queue holds up to 64 terminal replies separately from keystrokes and paste. User input goes
first at reply boundaries. A full reply queue drops the newest whole reply and increments
`dropped_query_replies` while display output continues. The host sends replies only in
noncanonical, no-echo mode, and discards queued replies if the program restores line input or echo.
A surviving foreground process sharing the PTY can still receive replies after the original shell
exits. The host discards replies when the foreground group changes, and discards pending keystrokes
and paste when it observes the original shell exit. Set `SessionOptions::query_replies` to false
to use display-only parsing and skip allocating a reply queue.

On Windows, `WindowsSession` runs one program on ConPTY behind the same `TerminalSession`
interface. Separate workers wait for input and output so a blocked paste leaves the screen live.
The owner polls bounded queues and receives a wake when workers make progress. Closing the owner
hands the pseudoconsole to a teardown worker, which can terminate the job even while a writer is
blocked.

## Native session benchmarks

`cargo xtask bench --platform` includes the native session benchmark on Linux, macOS, and Windows.
Add `--quick` to shorten the workloads. To run only the session benchmark, use
`cargo bench -p shellcraft-host-core --bench session -- --quick`. Omit `--quick` for the full workload.

On Linux and macOS, the benchmark builds the packaged PTY helper before measuring. For a direct
run with an already-built helper, add its absolute path as a benchmark argument after `--`. The benchmark starts
a local shell, checks input, screen damage, and exit, and counts allocations from the first poll.
On macOS it acknowledges the final output before the shell exits. On Linux it checks output from
a descendant after the shell exits.

On Windows, the session benchmark reports median, p95, and maximum input-to-screen
latency for an idle terminal owner and while the owner services console output from a second
session. The loaded result includes how many console bytes arrived during the measurement and
how many input samples overlapped a read from that session. Each latency sample ends when the
reply reaches the host's screen grid.
