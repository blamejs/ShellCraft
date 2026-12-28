# ShellCraft terminal session host

`InProcessSession` runs one local Unix terminal program behind `shellcraft-proto`'s
`TerminalSession` interface. The owner passes input through a bounded queue, polls one PTY turn,
and reads visible screen changes. The last output is processed before the program's exit status
becomes visible, so the client can still draw the final output after exit.

Start and drop the session on its owner thread, away from the window's event loop. Starting a
program invokes the packaged `craft-pty-helper` at the caller's absolute path. Dropping a live
session stops and reaps its child. Running one poll does not wait or allocate. The first host
supports a fixed screen size on the Unix platforms supported by `craft-pty`.

To measure the native round trip, build `craft-pty-helper` with `cargo build -p craft-pty
--bin craft-pty-helper`, then run `cargo bench -p shellcraft-host-core --bench session --
/absolute/path/to/craft-pty-helper`. The benchmark starts a local shell, checks ordered input,
screen damage and exit, and counts allocations from the first poll.
