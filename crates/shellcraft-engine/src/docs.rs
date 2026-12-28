//! Markdown generated from the command registry.

use crate::commands;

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
        "The MCP server is planned. This build provides the CLI and the command registry. The server will require both ",
        "`--automation-read-root` and `--automation-write-root` before it starts.\n\n",
        "## Registered tools\n\nTool names come from the command registry.\n",
    ));
    for spec in commands() {
        text.push_str(&format!("\n- `{}` in the `{}` toolset. {}", spec.id, spec.toolset, spec.summary));
    }
    text.push('\n');
    text
}
