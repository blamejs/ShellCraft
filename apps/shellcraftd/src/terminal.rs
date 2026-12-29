//! Unix terminal process launch and endpoint ownership.

mod attachment;

use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use craft_ipc::{Endpoint, RuntimeDir};
use serde_json::{Value, json};
use shellcraft_daemon_client::{DaemonError, discovery_io};
use shellcraft_proto::session::{ScreenSize, SessionId};
use shellcraft_proto::wire::terminal::supports_native_size;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::runtime::Handle;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};
use tokio::time::{Instant, timeout_at};

use crate::StartupError;

pub(crate) const OPEN_METHOD: &str = "terminal_open";
pub(crate) const HOST_ARGUMENT: &str = "--native-terminal-host";
const MAX_SESSIONS: usize = 64;
const MAX_STARTS: usize = 2;
const SOCKET_ATTEMPTS: usize = 8;
const HOST_START_TIMEOUT: Duration = Duration::from_secs(4);
const HOST_START_TIMED_OUT: DaemonError = DaemonError::Message("The terminal host did not finish starting in time.");
const MAX_START_ERROR_BYTES: usize = 512;
const START_READY: u8 = 0;
const START_ERROR: u8 = 1;
static CLEANUP_SLOTS: Semaphore = Semaphore::const_new(2);

#[derive(Clone)]
pub(crate) struct Hosts {
    directory: Arc<Path>,
    sessions: Arc<Mutex<HashSet<SessionId>>>,
    starting: Arc<Semaphore>,
}

impl Hosts {
    pub(crate) fn new(runtime: &RuntimeDir) -> Self {
        Self {
            directory: Arc::from(runtime.path()),
            sessions: Arc::new(Mutex::new(HashSet::with_capacity(MAX_SESSIONS))),
            starting: Arc::new(Semaphore::new(MAX_STARTS)),
        }
    }

    pub(crate) async fn open(&self, params: Value) -> Result<Value, StartupError> {
        let deadline = Instant::now() + HOST_START_TIMEOUT;
        let start = Arc::clone(&self.starting).try_acquire_owned().map_err(|_| DaemonError::Message("Terminal startup is busy. Try again."))?;
        let (reply, opened) = oneshot::channel();
        let launcher = self.clone();
        let runtime = Handle::current();
        thread::Builder::new().name("shellcraft-terminal-start".into()).spawn(move || {
            let _runtime = runtime.enter();
            if !reply.is_closed() {
                let _ = reply.send(launcher.launch(&params, start));
            }
        })?;
        let mut launched = timeout_at(deadline, opened).await.map_err(|_| HOST_START_TIMED_OUT)?.map_err(io::Error::other)??;
        launched.wait_ready(deadline).await?;
        Ok(launched.accept())
    }

    fn launch(&self, params: &Value, start: OwnedSemaphorePermit) -> Result<Launch, DaemonError> {
        let id = params.get("session_id").and_then(Value::as_str).and_then(|text| text.parse::<SessionId>().ok());
        let dimension = |key| params.get(key).and_then(Value::as_u64).and_then(|value| u16::try_from(value).ok());
        let (Some(id), Some(columns), Some(rows)) = (id, dimension("columns"), dimension("rows")) else {
            return Err(DaemonError::Message("Expected a session UUID and terminal dimensions."));
        };
        let size = ScreenSize { columns, rows };
        if id.as_uuid().is_nil() || !supports_native_size(size) {
            return Err(DaemonError::Message("Session UUID or terminal dimensions are out of range."));
        }
        let registration = SessionRegistration::reserve(&self.sessions, id)?;
        let executable = std::env::current_exe()?;
        if !executable.with_file_name("craft-pty-helper").is_file() {
            return Err(DaemonError::Message("The local terminal helper is missing."));
        }
        let (socket, file, endpoint) = allocate_socket(&self.directory)?;
        let fd: OwnedFd = socket.into();
        let (startup, report) = UnixStream::pair()?;
        startup.set_nonblocking(true)?;
        let startup = tokio::net::UnixStream::from_std(startup)?;
        let report: OwnedFd = report.into();
        let child = Command::new(executable)
            .arg(HOST_ARGUMENT)
            .arg(id.to_string())
            .arg(columns.to_string())
            .arg(rows.to_string())
            .stdin(Stdio::from(fd))
            .stdout(Stdio::from(report))
            .stderr(Stdio::null())
            .spawn()?;
        let process = HostProcess { child, cleanup: file.transfer(), registration };
        let response = json!({"session_id": id.to_string(), "endpoint": endpoint});
        Ok(Launch { response, process: Some(process), startup, start: Some(start) })
    }
}

struct HostProcess {
    child: Child,
    cleanup: Option<SocketIdentity>,
    registration: SessionRegistration,
}

struct Launch {
    response: Value,
    process: Option<HostProcess>,
    startup: tokio::net::UnixStream,
    start: Option<OwnedSemaphorePermit>,
}

/// Diagnostic received from the child, before the daemon adds a localized message.
#[derive(Debug)]
pub(super) struct HostStartupFailure(pub(super) String);

impl fmt::Display for HostStartupFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for HostStartupFailure {}

impl Launch {
    async fn wait_ready(&mut self, deadline: Instant) -> Result<(), StartupError> {
        let mut report = Vec::with_capacity(MAX_START_ERROR_BYTES + 1);
        let mut startup = (&mut self.startup).take((MAX_START_ERROR_BYTES + 1) as u64);
        timeout_at(deadline, startup.read_to_end(&mut report)).await.map_err(|_| HOST_START_TIMED_OUT)??;
        match report.as_slice() {
            [START_READY] => Ok(()),
            [START_ERROR, message @ ..] if !message.is_empty() => Err(HostStartupFailure(String::from_utf8_lossy(message).into_owned()).into()),
            _ => Err(DaemonError::Message("The terminal host exited before reporting its startup result.").into()),
        }
    }

    fn accept(mut self) -> Value {
        drop(self.start.take());
        self.response.take()
    }
}

struct SessionRegistration {
    sessions: Arc<Mutex<HashSet<SessionId>>>,
    id: SessionId,
}

impl SessionRegistration {
    fn reserve(sessions: &Arc<Mutex<HashSet<SessionId>>>, id: SessionId) -> Result<Self, DaemonError> {
        let mut active = sessions.lock().map_err(|_| io::Error::other("terminal session registration failed"))?;
        if active.contains(&id) {
            return Err(DaemonError::Message("This terminal session is already open."));
        }
        if active.len() == MAX_SESSIONS {
            return Err(DaemonError::Message("Too many active terminal sessions."));
        }
        active.insert(id);
        Ok(Self { sessions: Arc::clone(sessions), id })
    }
}

impl Drop for SessionRegistration {
    fn drop(&mut self) {
        if let Ok(mut active) = self.sessions.lock() {
            active.remove(&self.id);
        }
    }
}

fn allocate_socket(directory: &Path) -> Result<(UnixListener, SocketFile, Endpoint), DaemonError> {
    for _ in 0..SOCKET_ATTEMPTS {
        let nonce = craft_ipc::random_uuid().map_err(io::Error::other)?;
        let nonce = nonce.get(..8).ok_or_else(|| invalid("Invalid terminal socket name."))?;
        let path = socket_path(directory, nonce)?;
        let endpoint = Endpoint::Unix { path: path.to_str().ok_or(DaemonError::Message("The terminal socket path must be Unicode."))?.to_owned() };
        match SocketFile::bind(path) {
            Ok((socket, file)) => return Ok((socket, file, endpoint)),
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(DaemonError::Message("Could not allocate a terminal socket."))
}

impl Drop for Launch {
    fn drop(&mut self) {
        // A pending host tears down if the startup peer closes. A ready host with no
        // attachment uses its own deadline. Keep the startup slot until failure is reaped.
        if let Some(HostProcess { mut child, cleanup, registration }) = self.process.take()
            && let Ok(runtime) = Handle::try_current()
        {
            let start = self.start.take();
            runtime.spawn(async move {
                let _ = child.wait().await;
                if let Some(cleanup) = cleanup {
                    let _ = terminal_cleanup_io(move || cleanup.remove()).await;
                }
                drop(registration);
                drop(start);
            });
        }
    }
}

async fn terminal_cleanup_io<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, DaemonError> {
    let permit = CLEANUP_SLOTS.acquire().await.map_err(io::Error::other)?;
    discovery_io(move || {
        // Keep the slot occupied if the awaiting task is canceled during cleanup.
        let _permit = permit;
        work()
    })
    .await
}

pub(crate) fn run_host(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let pipe = UnixStream::from(rustix::io::fcntl_dupfd_cloexec(io::stdout(), 3)?);
    let mut startup = Some(pipe);
    let result = start_host(&mut args, &mut startup);
    if let Err(error) = &result
        && let Some(mut startup) = startup
    {
        let message = error.to_string();
        let mut end = message.len().min(MAX_START_ERROR_BYTES);
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        let _ = startup.write_all(&[START_ERROR]);
        let _ = startup.write_all(&message.as_bytes()[..end]);
    }
    result
}

fn start_host(args: &mut impl Iterator<Item = OsString>, startup: &mut Option<UnixStream>) -> io::Result<()> {
    rustix::stdio::dup2_stdout(File::open("/dev/null")?)?;
    let mut next = || args.next().and_then(|value| value.into_string().ok());
    let id = next().and_then(|text| text.parse::<SessionId>().ok());
    let columns = next().and_then(|text| text.parse().ok());
    let rows = next().and_then(|text| text.parse().ok());
    let (Some(id), Some(columns), Some(rows), None) = (id, columns, rows, args.next()) else {
        return Err(invalid("Invalid terminal host arguments."));
    };
    let size = ScreenSize { columns, rows };
    if id.as_uuid().is_nil() || !supports_native_size(size) {
        return Err(invalid("Session UUID or terminal dimensions are out of range."));
    }
    let listener = UnixListener::from(rustix::io::fcntl_dupfd_cloexec(io::stdin(), 3)?);
    let address = listener.local_addr()?;
    let path = address.as_pathname().ok_or_else(|| invalid("Missing inherited terminal endpoint."))?;
    let _file = SocketFile::at(path.to_path_buf())?;
    rustix::stdio::dup2_stdin(File::open("/dev/null")?)?;
    rustix::process::setsid()?;
    attachment::run(listener, id, size, || {
        startup.take().ok_or_else(|| io::Error::other("missing terminal startup channel"))?.write_all(&[START_READY])
    })
}

fn socket_path(root: &Path, nonce: &str) -> io::Result<PathBuf> {
    let name = format!("h-{nonce}.sock");
    let path = root.join(&name);
    #[cfg(target_os = "macos")]
    if path.as_os_str().as_encoded_bytes().len() >= 104 {
        use std::os::unix::fs::DirBuilderExt;
        let uid = rustix::process::geteuid().as_raw();
        let directory = PathBuf::from(format!("/tmp/shellcraft-{uid}"));
        match fs::DirBuilder::new().mode(0o700).create(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        let metadata = fs::symlink_metadata(&directory)?;
        if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o777 != 0o700 {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "The terminal runtime directory is not private."));
        }
        return Ok(directory.join(name));
    }
    Ok(path)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

struct SocketFile(Option<SocketIdentity>);

impl SocketFile {
    fn bind(path: PathBuf) -> io::Result<(UnixListener, Self)> {
        let listener = UnixListener::bind(&path)?;
        let file = Self::at(path)?;
        if let Some(identity) = &file.0 {
            fs::set_permissions(&identity.path, fs::Permissions::from_mode(0o600))?;
        }
        listener.set_nonblocking(true)?;
        Ok((listener, file))
    }

    fn at(path: PathBuf) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(&path)?;
        Ok(Self(Some(SocketIdentity { path, device: metadata.dev(), inode: metadata.ino() })))
    }

    fn transfer(mut self) -> Option<SocketIdentity> {
        self.0.take()
    }
}

impl Drop for SocketFile {
    fn drop(&mut self) {
        if let Some(identity) = &self.0 {
            identity.remove();
        }
    }
}

struct SocketIdentity {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl SocketIdentity {
    fn remove(&self) {
        if fs::symlink_metadata(&self.path).is_ok_and(|entry| entry.dev() == self.device && entry.ino() == self.inode) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_i18n::{I18n, Words};
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn terminal_cleanup_leaves_the_daemon_executor() -> Result<(), DaemonError> {
        let executor = thread::current().id();
        let worker = terminal_cleanup_io(|| thread::current().id()).await?;
        assert_ne!(worker, executor);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn translates_the_terminal_start_failure_and_preserves_the_system_detail() {
        let (startup, mut reporter) = tokio::net::UnixStream::pair().unwrap();
        let detail = "No such file or directory (os error 2)";
        reporter.write_all(&[START_ERROR]).await.unwrap();
        reporter.write_all(detail.as_bytes()).await.unwrap();
        drop(reporter);
        // Register readiness before starting the deadline so the paused clock never races I/O.
        startup.readable().await.unwrap();
        let mut launch = Launch { response: Value::Null, process: None, startup, start: None };
        let error = launch.wait_ready(Instant::now() + Duration::from_secs(2)).await.unwrap_err();
        assert!(error.is::<HostStartupFailure>());

        let text = "\tCould not start the terminal: {error}\tTerminal konnte nicht starten: {error}";
        let (catalog, problems) = I18n::from_owned([("de".into(), String::new(), text.to_owned())], &["de"]);
        assert!(problems.is_empty(), "{problems:?}");
        let language = catalog.languages()[1];
        let words = Words::from_i18n(Arc::new(catalog), language);
        assert_eq!(crate::error_detail(&words, error.as_ref()), "Terminal konnte nicht starten: No such file or directory (os error 2)");
    }
}
