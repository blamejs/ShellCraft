//! Markdown generated from the command registry.

use crate::{commands, mcp_commands};

/// The relative filenames and their current contents.
pub fn pages() -> [(&'static str, String); 2] {
    [("commands.md", command_reference()), ("mcp.md", mcp_reference())]
}

fn command_reference() -> String {
    let mut text = String::from("# Commands\n\nRegenerate this page with `shellcraft-cli app docs`.\n");
    for spec in commands() {
        let mut schema = spec.params_schema();
        schema.sort_all_objects();
        text.push_str(&format!(
            "\n## {}\n\n{}\n\n- Command ID `{}`\n- CLI `shellcraft-cli {}`\n- Toolset `{}`\n- Effects {}\n- GUI required {}\n\n### Parameter schema\n\n```json\n{}\n```\n",
            spec.title,
            spec.summary,
            spec.id,
            spec.cli.join(" "),
            spec.toolset,
            if spec.effects.is_empty() { "None".into() } else { spec.effects.join(", ") },
            if spec.effects.contains(&"ui") { "Yes" } else { "No" },
            schema,
        ));
    }
    text
}

fn mcp_reference() -> String {
    let mut text = String::from(concat!(
        "# Model Context Protocol\n\nRegenerate this page with `shellcraft-cli app docs`.\n\n",
        "Run the local server over standard input and output:\n\n",
        "```sh\nshellcraft-cli mcp --automation-read-root ./inputs --automation-write-root ./outputs\n```\n\n",
        "The Craft `AI-MCP` flag must be on and the agent app list must include ShellCraft. The current Launcher app list omits ",
        "ShellCraft and its generated commands pass only `mcp`. Automatic launch needs a Launcher update.\n\n",
        "For a manually configured development profile, register the app ID `shellcraft` with the absolute path to ",
        "`shellcraft-cli` and provide `mcp` and both root options as the command arguments. Each option can be repeated and ",
        "each root must be an existing directory. The standalone version tool reports the installed CLI version.\n\n",
        "Add `--daemon` to get the version from a running [local daemon](daemon.md). Set `SHELLCRAFT_RUNTIME_DIR` ",
        "to a directory within an automation read root in both processes.\n\n",
        "## Registered tools\n\nTool names come from the command registry.\n",
    ));
    for spec in mcp_commands() {
        text.push_str(&format!("\n- `{}` in the `{}` toolset. {}", spec.id, spec.toolset, spec.summary));
    }
    text.push('\n');
    text
}
