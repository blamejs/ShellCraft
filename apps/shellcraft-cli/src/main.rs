//! Command-line entry point for ShellCraft.

mod mcp;

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use craft_i18n::{Embedded, I18n, Word, WordTemplate, Words};
use serde_json::{Value, json};
use shellcraft_daemon_client::DaemonError;

const USAGE: &str = "\
Usage: shellcraft-cli app version [--json OBJECT]
       shellcraft-cli app version --daemon
       shellcraft-cli app docs [--output DIR]
       shellcraft-cli mcp --automation-read-root DIR --automation-write-root DIR

The version command writes JSON. The docs command writes commands.md and mcp.md to DIR, or docs by default.
The MCP command serves the registered tools over standard input and output.
";

// ShellCraft currently ships English source text without translated catalogs.
const CATALOGS: &Embedded = &[];

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let words = match CATALOGS {
        [] => Words::english(),
        catalogs => {
            let (catalog, _) = I18n::new(catalogs, &[]);
            let language = catalog.system_lang();
            Words::from_i18n(Arc::new(catalog), language)
        }
    };
    match run(&args, &mut io::stdout().lock(), &words) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "{error}");
            ExitCode::from(2)
        }
    }
}

fn run(args: &[OsString], output: &mut impl Write, words: &Words) -> Result<(), String> {
    let usage = || words.get(Word::plain(USAGE));
    let output_error = |error: io::Error| {
        WordTemplate::new(words.get(Word::plain("Could not write to standard output: {error}"))).fill(&[("error", &error.to_string())])
    };
    match args {
        [] => return output.write_all(usage().as_bytes()).map_err(output_error),
        [flag] if flag == "--help" || flag == "-h" => return output.write_all(usage().as_bytes()).map_err(output_error),
        [area, verb, flag] if area == "app" && matches!(verb.to_str(), Some("version" | "docs")) && (flag == "--help" || flag == "-h") => {
            return output.write_all(usage().as_bytes()).map_err(output_error);
        }
        [area, verb, rest @ ..] if area == "app" && verb == "docs" => return generate_docs(rest, words),
        [area, verb, flag] if area == "app" && verb == "version" && flag == "--daemon" => {
            let result = daemon_version(words)?;
            return writeln!(output, "{result}").map_err(output_error);
        }
        [command, rest @ ..] if command == "mcp" => return mcp::run(rest, output, words),
        _ => {}
    }

    let [area, verb, rest @ ..] = args else { return Err(usage().into_owned()) };
    let spec = shellcraft_engine::commands().iter().find(|spec| area == spec.cli[0] && verb == spec.cli[1]).ok_or_else(|| {
        let command = format!("{} {}", area.to_string_lossy(), verb.to_string_lossy());
        let message = WordTemplate::new(words.get(Word::plain("Unknown command '{command}'."))).fill(&[("command", &command)]);
        format!("{message}\n\n{}", usage())
    })?;
    let params: Value = match rest {
        [] => json!({}),
        [flag, value] if flag == "--json" => {
            let value = value.to_str().ok_or_else(|| words.get(Word::plain("JSON arguments must be UTF-8.")).into_owned())?;
            serde_json::from_str(value).map_err(|error| {
                WordTemplate::new(words.get(Word::plain("Invalid JSON arguments: {error}"))).fill(&[("error", &error.to_string())])
            })?
        }
        _ => return Err(usage().into_owned()),
    };
    let result = spec.execute(&params).map_err(|error| words.get(Word::plain(error.message())).into_owned())?;
    writeln!(output, "{result}").map_err(output_error)
}

fn daemon_version(words: &Words) -> Result<Value, String> {
    shellcraft_daemon_client::app_version().map_err(|error| daemon_version_error(words, error))
}

fn daemon_version_error(words: &Words, error: DaemonError) -> String {
    let detail = match error {
        DaemonError::Message(key) => words.get(Word::plain(key)).into_owned(),
        DaemonError::Detail(detail) => detail,
    };
    WordTemplate::new(words.get(Word::plain("Could not get the daemon version: {error}"))).fill(&[("error", &detail)])
}

fn generate_docs(args: &[OsString], words: &Words) -> Result<(), String> {
    let directory = match args {
        [] => Path::new("docs"),
        [flag, directory] if flag == "--output" && !directory.is_empty() => Path::new(directory),
        [flag, _] if flag == "--output" => return Err(words.get(Word::plain("The documentation output directory cannot be empty.")).into_owned()),
        _ => return Err(words.get(Word::plain(USAGE)).into_owned()),
    };
    std::fs::create_dir_all(directory).map_err(|error| path_error(words, "Could not create {path}: {error}", directory, &error))?;
    for (name, text) in shellcraft_engine::docs::pages() {
        let path = directory.join(name);
        craft_atomic::atomic_write(&path, text.as_bytes()).map_err(|error| path_error(words, "Could not write {path}: {error}", &path, &error))?;
    }
    Ok(())
}

fn path_error(words: &Words, key: &'static str, path: &Path, error: &io::Error) -> String {
    WordTemplate::new(words.get(Word::plain(key))).fill(&[("path", &path.to_string_lossy()), ("error", &error.to_string())])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_daemon_messages_and_keeps_system_details() {
        let missing = "No ShellCraft daemon is running.";
        let text = format!(
            "\t{missing}\tShellCraft-Daemon läuft nicht.\n\tCould not get the daemon version: {{error}}\tDaemon-Version nicht verfügbar: {{error}}"
        );
        let (catalog, problems) = I18n::from_owned([("de".into(), String::new(), text)], &["de"]);
        assert!(problems.is_empty(), "{problems:?}");
        let language = catalog.languages()[1];
        let words = Words::from_i18n(Arc::new(catalog), language);
        assert_eq!(daemon_version_error(&words, DaemonError::Message(missing)), "Daemon-Version nicht verfügbar: ShellCraft-Daemon läuft nicht.");
        assert_eq!(
            daemon_version_error(&words, DaemonError::Detail(missing.into())),
            "Daemon-Version nicht verfügbar: No ShellCraft daemon is running."
        );
    }
}
