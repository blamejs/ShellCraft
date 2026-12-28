use std::process::Command;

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
