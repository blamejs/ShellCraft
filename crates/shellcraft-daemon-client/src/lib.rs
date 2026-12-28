//! Discovery and a local request to a running ShellCraft daemon.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use craft_ipc::{Discovery, Endpoint, InstanceRecord, RuntimeDir};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

/// The app id in the daemon's per-user discovery record.
pub const DAEMON_ID: &str = "shellcraftd";
/// The first command exposed by the daemon.
pub const VERSION_METHOD: &str = "app_version";
/// Largest request or reply line for the daemon's bootstrap commands.
pub const MAX_LINE: usize = 8 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Open the Craft runtime directory or the development directory named for this run.
pub fn runtime_dir() -> Result<RuntimeDir, String> {
    match explicit_runtime_root()? {
        Some(path) => runtime_dir_at(&path),
        None => {
            let base = RuntimeDir::resolve().map_err(|error| error.to_string())?;
            runtime_dir_at(base.path())
        }
    }
}

/// Read the optional development override without opening or creating a directory.
pub fn explicit_runtime_root() -> Result<Option<PathBuf>, String> {
    let path = std::env::var_os("SHELLCRAFT_RUNTIME_DIR").filter(|path| !path.is_empty()).map(PathBuf::from);
    if path.as_ref().is_some_and(|path| !path.is_absolute()) {
        return Err("SHELLCRAFT_RUNTIME_DIR must be an absolute path.".into());
    }
    Ok(path)
}

/// Keep daemon discovery separate from other apps using the suite runtime.
pub fn daemon_runtime_path(root: &Path) -> PathBuf {
    root.join(DAEMON_ID)
}

fn runtime_dir_at(root: &Path) -> Result<RuntimeDir, String> {
    let base = RuntimeDir::at(root).map_err(|error| error.to_string())?;
    RuntimeDir::at(daemon_runtime_path(base.path())).map_err(|error| error.to_string())
}

/// Serialize publication, discovery scans and stale cleanup within the daemon directory.
pub fn lock_discovery(runtime: &RuntimeDir) -> io::Result<File> {
    let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(runtime.path().join(".discovery"))?;
    let deadline = Instant::now() + IO_TIMEOUT;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            Err(TryLockError::WouldBlock) => return Err(io::Error::new(io::ErrorKind::TimedOut, "The daemon discovery directory is busy.")),
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}

/// Ask the running local daemon for its version.
pub fn app_version() -> Result<Value, String> {
    app_version_in(&runtime_dir()?)
}

/// Query the daemon in a runtime directory selected by the caller.
pub fn app_version_in(directory: &RuntimeDir) -> Result<Value, String> {
    let records = {
        let _lock = lock_discovery(directory).map_err(|error| error.to_string())?;
        Discovery::scan(directory).map_err(|error| error.to_string())?
    };
    let record = records
        .iter()
        .filter(|record| record.app == DAEMON_ID)
        .max_by_key(|record| (record.started, record.pid))
        .ok_or("No ShellCraft daemon is running.")?;
    app_version_from(record, Instant::now() + IO_TIMEOUT)
}

/// Query an authorized discovery record within the caller's remaining time budget.
pub fn app_version_from(record: &InstanceRecord, deadline: Instant) -> Result<Value, String> {
    if Instant::now() >= deadline {
        return Err("The ShellCraft daemon request timed out.".into());
    }
    record.validate().map_err(|error| error.to_string())?;
    if record.app != DAEMON_ID {
        return Err("The discovery record describes a different app.".into());
    }
    let request = craft_control_protocol::request_line(1, Some(&record.token), VERSION_METHOD, &json!({}));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build().map_err(|error| error.to_string())?;
    let response = runtime
        .block_on(async { tokio::time::timeout_at(deadline.into(), exchange(&record.endpoint, request.as_bytes())).await })
        .map_err(|_| "The ShellCraft daemon did not respond in time.")?
        .map_err(|error| error.to_string())?;
    let reply: Value = serde_json::from_slice(&response).map_err(|error| error.to_string())?;
    if reply["id"].as_u64() != Some(1) {
        return Err("The daemon returned a different request id.".into());
    }
    craft_control_protocol::reply_result(&reply)
}

async fn exchange(endpoint: &Endpoint, request: &[u8]) -> io::Result<Vec<u8>> {
    #[cfg(unix)]
    let mut stream = match endpoint {
        Endpoint::Unix { path } => tokio::net::UnixStream::connect(path).await?,
        _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "The daemon did not advertise a Unix socket.")),
    };
    #[cfg(windows)]
    let mut stream = match endpoint {
        Endpoint::Pipe { name }
            if name.starts_with("craft-shellcraftd-") && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') =>
        {
            let address = format!(r"\\.\pipe\{name}");
            const ERROR_PIPE_BUSY: i32 = 231;
            loop {
                match tokio::net::windows::named_pipe::ClientOptions::new().open(&address) {
                    Ok(stream) => break stream,
                    Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY) => tokio::time::sleep(Duration::from_millis(5)).await,
                    Err(error) => return Err(error),
                }
            }
        }
        _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "The daemon did not advertise a local named pipe.")),
    };
    stream.write_all(request).await?;
    let mut response = Vec::new();
    BufReader::new(stream).take((MAX_LINE + 2) as u64).read_until(b'\n', &mut response).await?;
    let Some(line) = response.strip_suffix(b"\n") else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "The daemon returned an incomplete reply."));
    };
    if line.strip_suffix(b"\r").unwrap_or(line).len() > MAX_LINE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "The daemon reply exceeded the size limit."));
    }
    Ok(response)
}
