# Model Context Protocol

Regenerate this page with `shellcraft-cli app docs`.

Run the local server over standard input and output:

```sh
shellcraft-cli mcp --automation-read-root ./inputs --automation-write-root ./outputs
```

The Craft `AI-MCP` flag must be on and the agent app list must include ShellCraft. The current Launcher app list omits ShellCraft and its generated commands pass only `mcp`. Automatic launch needs a Launcher update.

For a manually configured development profile, register the app ID `shellcraft` with the absolute path to `shellcraft-cli` and provide `mcp` and both root options as the command arguments. Each option can be repeated and each root must be an existing directory. The standalone version tool reports the installed CLI version.

Add `--daemon` to get the version from a running [local daemon](daemon.md). Set `SHELLCRAFT_RUNTIME_DIR` to a directory within an automation read root in both processes.

## Registered tools

Tool names come from the command registry.

- `app_version` in the `app` toolset. Report the ShellCraft version.
