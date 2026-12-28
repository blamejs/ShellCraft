use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use craft_testkit::temp::TempDir;
use serde_json::{Value, json};

#[test]
fn version_uses_the_registered_command() {
    let output = Command::new(env!("CARGO_BIN_EXE_shellcraft-cli")).args(["app", "version", "--json", "{}"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let cli: Value = serde_json::from_slice(&output.stdout).unwrap();
    let registered = shellcraft_engine::command("app_version").unwrap().execute(&json!({})).unwrap();
    assert_eq!(cli, registered);
    assert_eq!(cli["version"].as_str(), Some(env!("CARGO_PKG_VERSION")));
}

#[test]
fn version_rejects_unrecognized_parameters() {
    let output = Command::new(env!("CARGO_BIN_EXE_shellcraft-cli")).args(["app", "version", "--json", r#"{"other":true}"#]).output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("takes an empty JSON object"));
}

#[test]
fn docs_rejects_an_explicitly_empty_output_directory() {
    let directory = TempDir::new("shellcraft-cli-docs").unwrap();
    let output =
        Command::new(env!("CARGO_BIN_EXE_shellcraft-cli")).current_dir(directory.path()).args(["app", "docs", "--output", ""]).output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("output directory cannot be empty"));
    assert!(std::fs::read_dir(directory.path()).unwrap().next().is_none());
}

#[test]
fn mcp_requires_roots_and_launcher_consent_and_serves_the_registered_version() {
    let directory = TempDir::new("shellcraft-cli-mcp").unwrap();
    let executable = env!("CARGO_BIN_EXE_shellcraft-cli");
    let cli = || {
        let mut command = Command::new(executable);
        command
            .arg("mcp")
            .env("CRAFT_FLAGS", "AI-MCP")
            .env("CRAFT_FLAGS_FILE", directory.path().join("flags.toml"))
            .env("CRAFT_MCP_DIR", directory.path());
        command
    };
    let no_roots = cli().output().unwrap();
    assert!(!no_roots.status.success());
    assert!(no_roots.stdout.is_empty());
    assert!(String::from_utf8_lossy(&no_roots.stderr).contains("MCP requires both"));

    let with_roots = || {
        let mut command = cli();
        command.arg("--automation-read-root").arg(directory.path()).arg("--automation-write-root").arg(directory.path());
        command
    };
    let disabled = with_roots().output().unwrap();
    assert!(!disabled.status.success());
    assert!(disabled.stdout.is_empty());
    assert!(String::from_utf8_lossy(&disabled.stderr).contains("AI agents settings"));

    let config = json!({"version": 1, "apps": [{"id": "shellcraft", "name": "ShellCraft", "command": executable}]});
    let apps_file = directory.path().join("apps.json");
    std::fs::write(&apps_file, config.to_string()).unwrap();
    for flag in ["--automation-read-root", "--automation-write-root"] {
        let one_root = cli().arg(flag).arg(directory.path()).output().unwrap();
        assert!(!one_root.status.success(), "{flag}");
        assert!(one_root.stdout.is_empty(), "{flag}");
        assert!(String::from_utf8_lossy(&one_root.stderr).contains("MCP requires both"), "{flag}");
    }
    let mut child = with_roots().stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "app_version", "arguments": {}}}),
    ];
    let mut input = child.stdin.take().unwrap();
    for request in requests {
        writeln!(input, "{request}").unwrap();
    }
    input.flush().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    assert_eq!(mcp_reply(&mut output).unwrap()["result"]["serverInfo"]["name"], "shellcraft");
    let tool_list = mcp_reply(&mut output).unwrap();
    let tools = tool_list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "app_version");
    assert_eq!(mcp_reply(&mut output).unwrap()["result"]["structuredContent"], json!({"version": env!("CARGO_PKG_VERSION")}));

    std::fs::remove_file(apps_file).unwrap();
    let call = json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "app_version", "arguments": {}}});
    writeln!(input, "{call}").unwrap();
    drop(input);
    let denied = mcp_reply(&mut output).unwrap();
    assert_eq!(denied["id"], 4);
    assert_eq!(denied["result"]["isError"], true);
    assert!(denied["result"].get("structuredContent").is_none());
    let mut trailing = String::new();
    assert_eq!(output.read_line(&mut trailing).unwrap(), 0);
    let exit = child.wait_with_output().unwrap();
    assert!(exit.status.success(), "{}", String::from_utf8_lossy(&exit.stderr));
}

fn mcp_reply(output: &mut impl BufRead) -> Result<Value, Box<dyn std::error::Error>> {
    let mut line = String::new();
    output.read_line(&mut line)?;
    Ok(serde_json::from_str(&line)?)
}
