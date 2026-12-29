# Local daemon

Start `shellcraftd` to serve commands over the per-user local command channel. In a second terminal,
run `shellcraft-cli app version --daemon` to read the running daemon's version as JSON.
Press Ctrl+C in the daemon terminal to stop it.

The command channel uses a Unix socket or a Windows named pipe. Set `SHELLCRAFT_RUNTIME_DIR` to the
same absolute private directory in both processes to try it in an isolated development session.

## Local terminal sessions on Unix

Build `shellcraftd` and `craft-pty-helper` into the same directory. The daemon accepts
`terminal_open` with a session UUID, columns and rows. It checks the requested size and returns a
private attachment endpoint. A separate host process opens the login shell for each session.

The client attaches over that endpoint and gets session status followed by a complete viewport.
The host sends changed rows as the shell runs and acknowledges each queued input. Disconnecting
preserves the live session and its viewport. The client can reconnect with the same session UUID
and endpoint. Sending an explicit close ends that session.
