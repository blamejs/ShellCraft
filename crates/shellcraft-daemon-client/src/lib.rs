//! Discovery and a local request to a running ShellCraft daemon.

use std::fmt;
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use craft_ipc::{Discovery, Endpoint, InstanceRecord, RuntimeDir};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::time::Instant;

/// The app id in the daemon's per-user discovery record.
pub const DAEMON_ID: &str = "shellcraftd";
/// The first command exposed by the daemon.
pub const VERSION_METHOD: &str = "app_version";
/// Diagnostic for a command missing from the daemon's command set.
pub const COMMAND_UNAVAILABLE: &str = "The daemon does not offer this command.";
const VERSION_ARGUMENTS: &str = "App Version takes an empty JSON object";
/// Largest request or reply line for the daemon's bootstrap commands.
pub const MAX_LINE: usize = 8 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const LOCK_RETRY: Duration = Duration::from_millis(5);

/// Distinguishes application messages from details supplied by the operating system or a library.
#[derive(Debug, PartialEq, Eq)]
pub enum DaemonError {
    Message(&'static str),
    Detail(String),
}

impl fmt::Display for DaemonError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(message) => formatter.write_str(message),
            Self::Detail(detail) => formatter.write_str(detail),
        }
    }
}

impl std::error::Error for DaemonError {}

impl From<io::Error> for DaemonError {
    fn from(error: io::Error) -> Self {
        Self::Detail(error.to_string())
    }
}

/// Open the Craft runtime directory or the development directory named for this run.
pub fn runtime_dir() -> Result<RuntimeDir, DaemonError> {
    match explicit_runtime_root()? {
        Some(path) => runtime_dir_at(&path),
        None => {
            let base = RuntimeDir::resolve().map_err(|error| DaemonError::Detail(error.to_string()))?;
            runtime_dir_at(base.path())
        }
    }
}

/// Read the optional development override without opening or creating a directory.
fn explicit_runtime_root() -> Result<Option<PathBuf>, DaemonError> {
    let path = std::env::var_os("SHELLCRAFT_RUNTIME_DIR").filter(|path| !path.is_empty()).map(PathBuf::from);
    if path.as_ref().is_some_and(|path| !path.is_absolute()) {
        return Err(DaemonError::Message("SHELLCRAFT_RUNTIME_DIR must be an absolute path."));
    }
    Ok(path)
}

/// Keep daemon discovery separate from other apps using the suite runtime.
fn daemon_runtime_path(root: &Path) -> PathBuf {
    root.join(DAEMON_ID)
}

fn runtime_dir_at(root: &Path) -> Result<RuntimeDir, DaemonError> {
    let base = RuntimeDir::at(root).map_err(|error| DaemonError::Detail(error.to_string()))?;
    RuntimeDir::at(daemon_runtime_path(base.path())).map_err(|error| DaemonError::Detail(error.to_string()))
}

/// Run one discovery filesystem operation off the async executor. Lifecycle callers await each
/// operation before starting the next, and the worker returns at most one result.
pub async fn discovery_io<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, DaemonError> {
    let (reply, receive) = tokio::sync::oneshot::channel();
    std::thread::Builder::new().name("shellcraft-discovery".into()).spawn(move || {
        let _ = reply.send(work());
    })?;
    receive.await.map_err(|error| DaemonError::Detail(error.to_string()))
}

/// Serialize publication, discovery scans and stale cleanup within the daemon directory.
pub async fn lock_discovery(runtime: &RuntimeDir) -> Result<File, DaemonError> {
    let runtime = runtime.clone();
    let lock = discovery_io(move || open_lock(&runtime)).await??;
    wait_for_lock(lock).await
}

fn open_lock(runtime: &RuntimeDir) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).create(true).truncate(false).open(runtime.path().join(".discovery"))
}

async fn wait_for_lock(lock: File) -> Result<File, DaemonError> {
    let deadline = Instant::now() + IO_TIMEOUT;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                tokio::time::sleep_until((Instant::now() + LOCK_RETRY).min(deadline)).await;
            }
            Err(TryLockError::WouldBlock) => return Err(DaemonError::Message("The daemon discovery directory is busy.")),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

/// Ask the running local daemon for its version.
pub fn app_version() -> Result<Value, DaemonError> {
    client_runtime()?.block_on(version_in(None))
}

/// Query the daemon in a runtime directory selected by the caller.
pub fn app_version_in(directory: &RuntimeDir) -> Result<Value, DaemonError> {
    client_runtime()?.block_on(version_in(Some(directory.clone())))
}

fn client_runtime() -> io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build()
}

async fn version_in(directory: Option<RuntimeDir>) -> Result<Value, DaemonError> {
    // Resolving the path and opening the discovery lock share one filesystem worker.
    let (directory, lock) = discovery_io(move || {
        let directory = match directory {
            Some(directory) => directory,
            None => runtime_dir()?,
        };
        let lock = open_lock(&directory)?;
        Ok::<_, DaemonError>((directory, lock))
    })
    .await??;
    let lock = wait_for_lock(lock).await?;
    let records = discovery_io(move || {
        let _lock = lock;
        Discovery::scan(&directory).map_err(|error| DaemonError::Detail(error.to_string()))
    })
    .await??;
    let record = records
        .iter()
        .filter(|record| record.app == DAEMON_ID)
        .max_by_key(|record| (record.started, record.pid))
        .ok_or(DaemonError::Message("No ShellCraft daemon is running."))?;
    app_version_from(record, Instant::now() + IO_TIMEOUT).await
}

/// Query an authorized discovery record within the caller's remaining time budget.
async fn app_version_from(record: &InstanceRecord, deadline: Instant) -> Result<Value, DaemonError> {
    if Instant::now() >= deadline {
        return Err(DaemonError::Message("The ShellCraft daemon request timed out."));
    }
    record.validate().map_err(|error| DaemonError::Detail(error.to_string()))?;
    if record.app != DAEMON_ID {
        return Err(DaemonError::Message("The discovery record describes a different app."));
    }
    let request = craft_control_protocol::request_line(1, Some(&record.token), VERSION_METHOD, &json!({}));
    let response = tokio::time::timeout_at(deadline, exchange(&record.endpoint, request.as_bytes()))
        .await
        .map_err(|_| DaemonError::Message("The ShellCraft daemon did not respond in time."))??;
    let reply: Value = serde_json::from_slice(&response).map_err(|error| DaemonError::Detail(error.to_string()))?;
    if reply["id"].as_u64() != Some(1) {
        return Err(DaemonError::Message("The daemon returned a different request id."));
    }
    craft_control_protocol::reply_result(&reply).map_err(response_error)
}

fn response_error(reason: String) -> DaemonError {
    match reason.as_str() {
        COMMAND_UNAVAILABLE => DaemonError::Message(COMMAND_UNAVAILABLE),
        VERSION_ARGUMENTS => DaemonError::Message(VERSION_ARGUMENTS),
        _ => DaemonError::Detail(reason),
    }
}

async fn exchange(endpoint: &Endpoint, request: &[u8]) -> Result<Vec<u8>, DaemonError> {
    #[cfg(unix)]
    let mut stream = match endpoint {
        Endpoint::Unix { path } => tokio::net::UnixStream::connect(path).await?,
        _ => return Err(DaemonError::Message("The daemon did not advertise a Unix socket.")),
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
                    Err(error) => return Err(error.into()),
                }
            }
        }
        _ => return Err(DaemonError::Message("The daemon did not advertise a local named pipe.")),
    };
    stream.write_all(request).await?;
    let mut response = Vec::new();
    BufReader::new(stream).take((MAX_LINE + 2) as u64).read_until(b'\n', &mut response).await?;
    let Some(line) = response.strip_suffix(b"\n") else {
        return Err(DaemonError::Message("The daemon returned an incomplete reply."));
    };
    if line.strip_suffix(b"\r").unwrap_or(line).len() > MAX_LINE {
        return Err(DaemonError::Message("The daemon reply exceeded the size limit."));
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use std::future::{Future, poll_fn};
    use std::pin::pin;
    use std::task::Poll;

    use super::*;

    #[test]
    fn a_contended_discovery_lock_leaves_the_executor_free_to_release_it() {
        let directory = tempfile::tempdir().expect("temporary discovery directory");
        let discovery = RuntimeDir::at(directory.path().join("discovery")).expect("valid discovery directory");
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().expect("single-thread executor");
        runtime.block_on(async {
            let held = lock_discovery(&discovery).await.expect("first discovery lock");
            let next = open_lock(&discovery).expect("second lock handle");
            tokio::time::pause();
            let mut waiting = pin!(wait_for_lock(next));
            poll_fn(|cx| {
                assert!(matches!(waiting.as_mut().poll(cx), Poll::Pending));
                Poll::Ready(())
            })
            .await;
            held.set_len(7).expect("write to the discovery lock before releasing it");
            drop(held);
            tokio::time::advance(LOCK_RETRY).await;
            let next = waiting.await.expect("acquire the lock after the holder releases it");
            assert_eq!(next.metadata().unwrap().len(), 7);
        });
    }

    #[test]
    fn daemon_reply_uses_known_translation_keys_and_preserves_other_reasons() {
        assert_eq!(response_error(COMMAND_UNAVAILABLE.into()), DaemonError::Message(COMMAND_UNAVAILABLE));
        let detail = "Daemon protocol rejected the request";
        assert_eq!(response_error(detail.into()), DaemonError::Detail(detail.into()));
    }
}
