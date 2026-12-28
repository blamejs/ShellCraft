# ShellCraft terminal session host

`InProcessSession` runs one local Unix terminal program behind `shellcraft-proto`'s
`TerminalSession` interface. The owner passes input through a bounded queue, polls one PTY turn,
and reads visible screen changes and bounded scrollback. The shell's exit status and the end of
terminal output are independent. The client can keep polling to draw remaining output after the
shell exits.

Starting a program gives the caller a pending handle. Its worker invokes the packaged
`craft-pty-helper` at the caller's absolute path, while the owner continues servicing existing
sessions. Teardown hands the PTY and any unreaped child to the cleanup worker.
One poll is nonblocking and allocation-free. The first host supports a fixed screen size on the
Unix platforms supported by `craft-pty`. The built-in login shell uses `TERM=dumb` for the
plain-text screen and its basic editing controls.

`cargo xtask bench --platform --quick` runs the native round trip on Linux. The benchmark builds
the packaged PTY helper before measuring, or takes its absolute path after `cargo bench -p
shellcraft-host-core --bench session --`. It starts a local shell, checks input, screen damage and
exit, and counts allocations from the first poll.
