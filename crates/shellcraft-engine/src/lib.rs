//! ShellCraft's command metadata and dispatch, independent of any UI or transport.

pub mod docs;

use std::fmt;

use serde_json::{Value, json};

/// A command and the metadata shared by its callers and documentation.
pub struct ToolSpec {
    pub id: &'static str,
    pub cli: [&'static str; 2],
    pub title: &'static str,
    pub summary: &'static str,
    pub toolset: &'static str,
    pub effects: &'static [&'static str],
    schema: fn() -> Value,
    run: fn(&Value) -> Result<Value, CommandError>,
}

impl ToolSpec {
    /// The JSON schema for this command's parameters.
    pub fn params_schema(&self) -> Value {
        (self.schema)()
    }

    /// Validate and execute the command with its caller's JSON parameters.
    pub fn execute(&self, params: &Value) -> Result<Value, CommandError> {
        (self.run)(params)
    }
}

/// A command rejected at its registered entry point.
#[derive(Debug, PartialEq, Eq)]
pub struct CommandError(&'static str);

impl CommandError {
    /// English text used as the translation key by command hosts.
    pub fn message(&self) -> &'static str {
        self.0
    }
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for CommandError {}

/// Commands implemented in this build.
pub fn commands() -> &'static [ToolSpec] {
    &COMMANDS
}

/// Look up a tool by its transport-independent identifier.
pub fn command(id: &str) -> Option<&'static ToolSpec> {
    commands().iter().find(|spec| spec.id == id)
}

/// Commands that the local stdio server exposes.
pub fn mcp_commands() -> impl Iterator<Item = &'static ToolSpec> {
    commands().iter().filter(|spec| spec.id == "app_version")
}

static COMMANDS: [ToolSpec; 1] = [ToolSpec {
    id: "app_version",
    cli: ["app", "version"],
    title: "App Version",
    summary: "Report the ShellCraft version.",
    toolset: "app",
    effects: &[],
    schema: || json!({"type": "object", "properties": {}, "additionalProperties": false}),
    run: |params| {
        if !params.as_object().is_some_and(serde_json::Map::is_empty) {
            return Err(CommandError("App Version takes an empty JSON object"));
        }
        Ok(json!({"version": env!("CARGO_PKG_VERSION")}))
    },
}];
