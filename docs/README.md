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

## Importing terminal palettes in Rust

Enable the `palette-import` feature on the workspace’s `shellcraft-model` dependency. The importer
reads XML and binary property lists up to 256 KiB. It returns the supplied color slots as normalized
RGBA and retains each declared color-space name.

```rust
use shellcraft_model::terminal_palette::{PaletteColor, PaletteImportError, PaletteSlot, import_property_list_palette};

fn stored_foreground(bytes: &[u8]) -> Result<Option<PaletteColor>, PaletteImportError> {
    let palette = import_property_list_palette(bytes)?;
    Ok(palette.color(PaletteSlot::Foreground).cloned())
}
```

A partial palette can omit the foreground or any other individual color slot. An invalid property
list or a malformed recognized color returns an import error.
