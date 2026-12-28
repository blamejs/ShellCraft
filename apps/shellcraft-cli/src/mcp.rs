//! ShellCraft's local MCP server.

use std::ffi::OsString;
use std::fs::{File, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

use craft_control::agents::launcher_allows;
use craft_i18n::{Word, WordTemplate, Words};
#[cfg(unix)]
use craft_ipc::Endpoint;
use craft_ipc::InstanceRecord;
use craft_mcp::roots::{Access, Roots};
use craft_mcp_server as mcp_server;
use mcp_server::{Effect, Info, Server, Tools};
use serde_json::Value;

const APP_ID: &str = "shellcraft";
const READ_ROOT: &str = "--automation-read-root";
const WRITE_ROOT: &str = "--automation-write-root";
const MAX_REQUEST_BYTES: usize = 64 * 1024;
const MAX_DISCOVERY_BYTES: u64 = 16 * 1024;
const MAX_DISCOVERY_ENTRIES: usize = 4096;
const MAX_DISCOVERY_RECORDS: usize = 128;
const DAEMON_TIMEOUT: Duration = Duration::from_secs(5);
const DISABLED: &str = "Enable ShellCraft in the ArtCraft Launcher's AI agents settings to use MCP.";

pub(crate) fn run(args: &[OsString], output: &mut impl Write, words: &Words) -> Result<(), String> {
    if matches!(args, [flag] if flag == "-h" || flag == "--help") {
        return writeln!(
            output,
            "{}",
            words.get(Word::plain("Usage: shellcraft-cli mcp [--daemon] --automation-read-root DIR --automation-write-root DIR"))
        )
        .map_err(|error| detail(words, "Could not write MCP help: {error}", &error.to_string()));
    }
    let args = parse_args(args, words)?;
    if !launcher_allows(APP_ID) {
        return Err(words.get(Word::plain(DISABLED)).into_owned());
    }
    let roots = Roots::required(&args.read_roots, &args.write_roots)
        .map_err(|error| detail(words, "Invalid automation roots: {error}", &error.to_string()))?;
    let tools = VersionTools { words, roots, daemon: args.daemon, pending: None };
    let info = Info { name: APP_ID, title: "ShellCraft", version: env!("CARGO_PKG_VERSION"), max_line: MAX_REQUEST_BYTES };
    let mut server = Server::new(info, tools).with_options(mcp_server::Options { strict_request_ids: true, ..mcp_server::Options::default() });
    server.serve(io::stdin().lock(), output).map_err(|error| detail(words, "The MCP server stopped: {error}", &error.to_string()))
}

#[derive(Default)]
struct Options {
    read_roots: Vec<PathBuf>,
    write_roots: Vec<PathBuf>,
    daemon: bool,
}

fn parse_args(args: &[OsString], words: &Words) -> Result<Options, String> {
    let mut options = Options::default();
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let roots = match flag.to_str() {
            Some("--daemon") => {
                options.daemon = true;
                continue;
            }
            Some(READ_ROOT) => &mut options.read_roots,
            Some(WRITE_ROOT) => &mut options.write_roots,
            _ => {
                return Err(WordTemplate::new(words.get(Word::plain("Unknown MCP option '{flag}'."))).fill(&[("flag", &flag.to_string_lossy())]));
            }
        };
        let root = args.next().filter(|path| !path.is_empty() && !path.to_string_lossy().starts_with("--")).ok_or_else(|| {
            WordTemplate::new(words.get(Word::plain("MCP option '{flag}' needs a directory."))).fill(&[("flag", &flag.to_string_lossy())])
        })?;
        roots.push(PathBuf::from(root));
    }
    if options.read_roots.is_empty() || options.write_roots.is_empty() {
        return Err(words.get(Word::plain("MCP requires both --automation-read-root and --automation-write-root.")).into_owned());
    }
    Ok(options)
}

fn detail(words: &Words, key: &'static str, error: &str) -> String {
    WordTemplate::new(words.get(Word::plain(key))).fill(&[("error", error)])
}

struct VersionTools<'a> {
    words: &'a Words,
    roots: Roots,
    daemon: bool,
    pending: Option<Receiver<Result<Value, String>>>,
}

impl VersionTools<'_> {
    fn daemon_version(&mut self) -> Result<Value, String> {
        if self.pending.as_ref().is_some_and(|pending| matches!(pending.try_recv(), Err(TryRecvError::Empty))) {
            return Err("The previous ShellCraft daemon request is still finishing.".into());
        }
        self.pending = None;
        let roots = self.roots.clone();
        let (sender, receiver) = mpsc::channel();
        let deadline = Instant::now() + DAEMON_TIMEOUT;
        std::thread::Builder::new()
            .name("shellcraft-mcp-daemon".into())
            .spawn(move || {
                let _ = sender.send(Self::read_daemon_version(&roots, deadline));
            })
            .map_err(|error| error.to_string())?;
        match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                // Keep the receiver until the worker exits so retries cannot accumulate blocked workers.
                self.pending = Some(receiver);
                Err("The ShellCraft daemon request timed out.".into())
            }
            Err(RecvTimeoutError::Disconnected) => Err("The ShellCraft daemon request stopped before returning a result.".into()),
        }
    }

    fn read_daemon_version(roots: &Roots, deadline: Instant) -> Result<Value, String> {
        let root = shellcraft_daemon_client::explicit_runtime_root()?
            .ok_or("Set SHELLCRAFT_RUNTIME_DIR inside an automation read root to use MCP with the daemon.")?;
        let candidate = shellcraft_daemon_client::daemon_runtime_path(&root);
        let directory = roots.check(&candidate, Access::Read).map_err(|error| error.to_string())?;
        let mut newest: Option<InstanceRecord> = None;
        let mut records = 0;
        for (index, entry) in std::fs::read_dir(&directory).map_err(|error| error.to_string())?.enumerate() {
            if Instant::now() >= deadline {
                return Err("The ShellCraft daemon request timed out.".into());
            }
            if index == MAX_DISCOVERY_ENTRIES {
                return Err("The ShellCraft daemon directory scan reached its entry limit.".into());
            }
            let entry = entry.map_err(|error| error.to_string())?;
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|name| name.strip_prefix("shellcraftd-")).and_then(|name| name.strip_suffix(".json")).and_then(|pid| pid.parse::<u32>().ok()) else {
                continue;
            };
            records += 1;
            if records > MAX_DISCOVERY_RECORDS {
                return Err("The ShellCraft daemon directory scan reached its record limit.".into());
            }
            if let Some(record) = Self::daemon_record(roots, &entry, pid)
                && newest.as_ref().is_none_or(|current| (record.started, record.pid) > (current.started, current.pid))
            {
                newest = Some(record);
            }
        }
        let record = newest.ok_or("No ShellCraft daemon was found in the automation read roots.")?;
        #[cfg(unix)]
        if let Endpoint::Unix { path } = &record.endpoint {
            roots.check(Path::new(path), Access::Read).map_err(|error| error.to_string())?;
        }
        shellcraft_daemon_client::app_version_from(&record, deadline)
    }

    fn daemon_record(roots: &Roots, entry: &std::fs::DirEntry, pid: u32) -> Option<InstanceRecord> {
        if !entry.file_type().ok()?.is_file() {
            return None;
        }
        let lock_path = roots.check(&entry.path().with_extension("lock"), Access::Read).ok()?;
        let lock = open_discovery_file(&lock_path).ok()?;
        if !matches!(lock.try_lock_shared(), Err(TryLockError::WouldBlock)) {
            return None;
        }
        let path = roots.check(&entry.path(), Access::Read).ok()?;
        let mut bytes = Vec::new();
        open_discovery_file(&path).ok()?.take(MAX_DISCOVERY_BYTES + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 > MAX_DISCOVERY_BYTES {
            return None;
        }
        let record: InstanceRecord = serde_json::from_slice(&bytes).ok()?;
        (record.app == shellcraft_daemon_client::DAEMON_ID && record.pid == pid && record.validate().is_ok()).then_some(record)
    }
}

fn open_discovery_file(path: &Path) -> io::Result<File> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "The discovery entry is not a regular file.");
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(invalid());
    }
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags, open};
        File::from(open(path, OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?)
    };
    #[cfg(not(unix))]
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid());
    }
    Ok(file)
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
        let local = spec.execute(args).map_err(|error| self.words.get(Word::plain(error.message())).into_owned());
        let version = if self.daemon { local.and_then(|_| self.daemon_version()) } else { local };
        match version {
            Ok(value) => {
                let mut result = mcp_server::text_result(value.to_string(), false);
                result["structuredContent"] = value;
                result
            }
            Err(error) => mcp_server::text_result(error, true),
        }
    }
}
