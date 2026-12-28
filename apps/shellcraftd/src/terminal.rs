//! Unix terminal process launch and endpoint ownership.

mod attachment;

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::thread;

use craft_ipc::{Endpoint, RuntimeDir};
use serde_json::{Value, json};
use shellcraft_daemon_client::DaemonError;
use shellcraft_proto::session::{ScreenSize, SessionId};
use shellcraft_proto::wire::terminal::supports_native_size;
use tokio::process::{Child, Command};
use tokio::runtime::Handle;
use tokio::sync::{Semaphore, oneshot};

pub(crate) const OPEN_METHOD: &str = "terminal_open";
pub(crate) const HOST_ARGUMENT: &str = "--native-terminal-host";
const MAX_SESSIONS: usize = 64;
const MAX_STARTS: usize = 2;
const SOCKET_ATTEMPTS: usize = 8;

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

    pub(crate) async fn open(&self, params: Value) -> Result<Value, DaemonError> {
        let start = Arc::clone(&self.starting).try_acquire_owned().map_err(|_| DaemonError::Message("Terminal startup is busy. Try again."))?;
        let (reply, opened) = oneshot::channel();
        let launcher = self.clone();
        let runtime = Handle::current();
        thread::Builder::new().name("shellcraft-terminal-start".into()).spawn(move || {
            let _start = start;
            let _runtime = runtime.enter();
            if !reply.is_closed() {
                let _ = reply.send(launcher.launch(&params));
            }
        })?;
        let launched = opened.await.map_err(io::Error::other)??;
        Ok(launched.accept())
    }

    fn launch(&self, params: &Value) -> Result<Launch, DaemonError> {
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
        let child = Command::new(executable)
            .arg(HOST_ARGUMENT)
            .arg(id.to_string())
            .arg(columns.to_string())
            .arg(rows.to_string())
            .stdin(Stdio::from(fd))
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()?;
        let process = HostProcess { child, cleanup: file.transfer(), registration };
        let response = json!({"session_id": id.to_string(), "endpoint": endpoint});
        Ok(Launch { response, process: Some(process) })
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
}

impl Launch {
    fn accept(mut self) -> Value {
        if let Some(HostProcess { mut child, cleanup, registration }) = self.process.take() {
            tokio::spawn(async move {
                let _ = child.wait().await;
                if let Some(cleanup) = cleanup {
                    cleanup.remove();
                }
                drop(registration);
            });
        }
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
        // A cancelled daemon request never hands the endpoint to its client.
        if let Some(process) = &mut self.process {
            let _ = process.child.start_kill();
            if let Some(cleanup) = process.cleanup.take() {
                cleanup.remove();
            }
        }
    }
}

pub(crate) fn run_host(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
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
    attachment::run(listener, id, size)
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
