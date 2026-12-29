# ShellCraft documentation

This folder holds the ShellCraft documentation. Each page arrives with the feature it describes.

- [`../README.md`](../README.md): what ShellCraft is, how to build it and how to run the checks.
- [Commands](commands.md) lists the registered commands, CLI syntax, and parameters.
- [MCP](mcp.md) describes command names and availability for Model Context Protocol.
- [Local daemon](daemon.md) describes how to query a running ShellCraft daemon.
- [`../ROADMAP.md`](../ROADMAP.md): the planned milestones.
- [`../AGENTS.md`](../AGENTS.md): the rules for changes to this repository, including the crate
  layers and the checks.

## Preview screenshots

Run `cargo run -p shellcraft -- --help` to list the available screens. To save the Settings
preview as a PNG, run this command from a graphical desktop session:

```sh
cargo run -p shellcraft -- --screenshot settings settings.png
```

The preview opens, captures the requested screen, and closes. It uses sample data.
