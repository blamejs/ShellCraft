# Local daemon

Start `shellcraftd` to serve commands over the per-user local command channel. In a second terminal,
run `shellcraft-cli app version --daemon` to read the running daemon's version as JSON.
Press Ctrl+C in the daemon terminal to stop it.

For MCP, add `--daemon` alongside the options described in [Model Context Protocol](mcp.md).

The channel currently serves only the version command. It uses a Unix socket or a Windows named
pipe. Set `SHELLCRAFT_RUNTIME_DIR` to the same absolute private directory in both processes to try the
command in an isolated development session.
