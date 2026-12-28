//! ShellCraft's local MCP server.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;

use craft_control::agents::launcher_allows;
use craft_i18n::{Word, WordTemplate, Words};
use craft_mcp::roots::Roots;
use craft_mcp_server as mcp_server;
use mcp_server::{Effect, Info, Server, Tools};
use serde_json::Value;

const APP_ID: &str = "shellcraft";
const READ_ROOT: &str = "--automation-read-root";
const WRITE_ROOT: &str = "--automation-write-root";
const MAX_REQUEST_BYTES: usize = 64 * 1024;
const DISABLED: &str = "Enable ShellCraft in the ArtCraft Launcher's AI agents settings to use MCP.";

pub(crate) fn run(args: &[OsString], output: &mut impl Write, words: &Words) -> Result<(), String> {
    if matches!(args, [flag] if flag == "-h" || flag == "--help") {
        return writeln!(output, "{}", words.get(Word::plain("Usage: shellcraft-cli mcp --automation-read-root DIR --automation-write-root DIR")))
            .map_err(|error| detail(words, "Could not write MCP help: {error}", &error.to_string()));
    }
    let (read, write) = root_args(args, words)?;
    if !launcher_allows(APP_ID) {
        return Err(words.get(Word::plain(DISABLED)).into_owned());
    }
    Roots::required(&read, &write).map_err(|error| detail(words, "Invalid automation roots: {error}", &error.to_string()))?;
    let tools = VersionTools { words };
    let info = Info { name: APP_ID, title: "ShellCraft", version: env!("CARGO_PKG_VERSION"), max_line: MAX_REQUEST_BYTES };
    let mut server = Server::new(info, tools).with_options(mcp_server::Options { strict_request_ids: true, ..mcp_server::Options::default() });
    server.serve(io::stdin().lock(), output).map_err(|error| detail(words, "The MCP server stopped: {error}", &error.to_string()))
}

fn root_args(args: &[OsString], words: &Words) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    let (mut read, mut write) = (Vec::new(), Vec::new());
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let roots = match flag.to_str() {
            Some(READ_ROOT) => &mut read,
            Some(WRITE_ROOT) => &mut write,
            _ => {
                return Err(WordTemplate::new(words.get(Word::plain("Unknown MCP option '{flag}'."))).fill(&[("flag", &flag.to_string_lossy())]));
            }
        };
        let root = args.next().filter(|path| !path.is_empty() && !path.to_string_lossy().starts_with("--")).ok_or_else(|| {
            WordTemplate::new(words.get(Word::plain("MCP option '{flag}' needs a directory."))).fill(&[("flag", &flag.to_string_lossy())])
        })?;
        roots.push(PathBuf::from(root));
    }
    if read.is_empty() || write.is_empty() {
        return Err(words.get(Word::plain("MCP requires both --automation-read-root and --automation-write-root.")).into_owned());
    }
    Ok((read, write))
}

fn detail(words: &Words, key: &'static str, error: &str) -> String {
    WordTemplate::new(words.get(Word::plain(key))).fill(&[("error", error)])
}

struct VersionTools<'a> {
    words: &'a Words,
}

impl Tools for VersionTools<'_> {
    fn instructions(&self) -> String {
        self.words.get(Word::plain("Use App Version to read the installed ShellCraft version.")).into_owned()
    }

    fn list(&mut self) -> Vec<Value> {
        shellcraft_engine::mcp_commands()
            .map(|spec| {
                let title = self.words.get(Word::plain(spec.title));
                let summary = self.words.get(Word::plain(spec.summary));
                mcp_server::tool(spec.id, &title, &summary, spec.params_schema(), Effect::ReadOnly)
            })
            .collect()
    }

    fn call(&mut self, name: &str, args: &Value) -> Value {
        if !launcher_allows(APP_ID) {
            return mcp_server::text_result(self.words.get(Word::plain(DISABLED)), true);
        }
        let Some(spec) = shellcraft_engine::mcp_commands().find(|spec| spec.id == name) else {
            return mcp_server::text_result(self.words.get(Word::plain("Unknown ShellCraft tool.")), true);
        };
        match spec.execute(args) {
            Ok(value) => {
                let mut result = mcp_server::text_result(value.to_string(), false);
                result["structuredContent"] = value;
                result
            }
            Err(error) => mcp_server::text_result(self.words.get(Word::plain(error.message())), true),
        }
    }
}
