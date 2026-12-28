//! Starting a program on a new PTY.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, SendError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use mio::unix::SourceFd;
use mio::{Events, Interest, Poll, Token};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::process::{Pid, Signal};

use super::pty::Pty;
use crate::PtySize;

/// The shell used when `SHELL` does not name one.
#[cfg(not(target_os = "android"))]
pub const FALLBACK_SHELL: &str = "/bin/sh";
/// The shell used when `SHELL` does not name one.
#[cfg(target_os = "android")]
pub const FALLBACK_SHELL: &str = "/system/bin/sh";

/// The user's login shell: `SHELL` when it names an executable file by an absolute path, and
/// [`FALLBACK_SHELL`] otherwise.
pub fn login_shell() -> PathBuf {
    shell_from(std::env::var_os("SHELL").as_deref())
}

/// The login shell that `value`, a value of `SHELL`, names; [`login_shell`] reads the process
/// environment.
pub fn shell_from(value: Option<&OsStr>) -> PathBuf {
    if let Some(v) = value {
        let path = Path::new(v);
        if path.is_absolute() && is_executable_file(path) {
            return path.to_path_buf();
        }
    }
    PathBuf::from(FALLBACK_SHELL)
}

fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// A program to start on a new PTY.
///
/// The program leads a new session, and the PTY is its controlling terminal, so the terminal's
/// line discipline sends `SIGINT` for Ctrl+C and `SIGHUP` on hangup to it and its jobs. Its
/// standard input, output and error are the terminal. It inherits the environment of the calling
/// process apart from the changes made with [`env`](Self::env) and
/// [`env_remove`](Self::env_remove).
#[derive(Clone, Debug)]
pub struct Spawn {
    program: PathBuf,
    args: Vec<OsString>,
    login: bool,
    cwd: Option<PathBuf>,
    env: Vec<(OsString, Option<OsString>)>,
    size: PtySize,
    launch_timeout: Duration,
}

impl Spawn {
    /// Starts `program` with no arguments, not as a login shell.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            login: false,
            cwd: None,
            env: Vec::new(),
            size: PtySize::default(),
            launch_timeout: Duration::from_secs(10),
        }
    }

    /// Starts the user's [`login_shell`] as a login shell.
    pub fn login_shell() -> Self {
        Self::new(login_shell()).login(true)
    }

    /// Adds an argument.
    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Adds arguments.
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Starts the program as a login shell: its `argv[0]` is its file name with a leading `-`,
    /// for example `-zsh`.
    pub fn login(mut self, login: bool) -> Self {
        self.login = login;
        self
    }

    /// The working folder of the program.
    pub fn current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    /// Sets an environment variable for the program.
    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((key.into(), Some(value.into())));
        self
    }

    /// Removes an environment variable for the program.
    pub fn env_remove(mut self, key: impl Into<OsString>) -> Self {
        self.env.push((key.into(), None));
        self
    }

    /// Sets or removes an inherited variable unless this launch already configures it explicitly.
    pub fn env_default(mut self, key: impl Into<OsString>, value: Option<&OsStr>) -> Self {
        let key = key.into();
        if !self.env.iter().any(|(configured, _)| configured == &key) {
            self.env.push((key, value.map(OsStr::to_os_string)));
        }
        self
    }

    /// The terminal size the program starts with (24 by 80 unless set).
    pub fn size(mut self, size: PtySize) -> Self {
        self.size = size;
        self
    }

    /// Sets the maximum time to wait for terminal startup. Cleanup can continue afterward.
    pub fn launch_timeout(mut self, timeout: Duration) -> Self {
        self.launch_timeout = timeout;
        self
    }

    /// The program's `argv[0]`.
    pub fn argv0(&self) -> OsString {
        if !self.login {
            return self.program.clone().into_os_string();
        }
        let name = self.program.file_name().unwrap_or(self.program.as_os_str());
        let mut v = Vec::with_capacity(name.len() + 1);
        v.push(b'-');
        v.extend_from_slice(name.as_bytes());
        OsString::from_vec(v)
    }

    /// Opens a new PTY, sets its size and starts the program through the packaged
    /// `craft-pty-helper` executable at the absolute path `helper`. Start the program off the UI
    /// thread: this call waits for the helper to finish setting up and launch it. The parent keeps
    /// only the master; the terminal side is open only in the child, so the master reads
    /// [`ReadResult::Closed`](crate::ReadResult::Closed) once the child and its jobs have closed
    /// it.
    pub fn spawn(&self, helper: &Path) -> io::Result<(Pty, Child)> {
        let deadline = self.launch_deadline(helper)?;
        let (reply, result) = mpsc::sync_channel(0);
        let launch = self.clone();
        let helper = helper.to_path_buf();
        // The OS can block in spawn or reap. Keep those waits on the worker so an expired
        // startup can return promptly and the worker still owns cleanup of any late child.
        thread::Builder::new().name("craft-pty-launch".into()).spawn(move || deliver_launch(reply, launch.start(&helper, deadline)))?;
        match result.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => Err(launch_timeout()),
            Err(RecvTimeoutError::Disconnected) => Err(io::Error::other("terminal launch worker stopped before returning a result")),
        }
    }

    /// Opens a new PTY and launches the program on the caller's dedicated startup worker.
    ///
    /// The timeout bounds the helper's I/O. OS startup and cleanup can take longer. Use this
    /// when a nonblocking handoff already lets the session owner poll for a launch result.
    pub fn spawn_on_worker(&self, helper: &Path) -> io::Result<(Pty, Child)> {
        self.start(helper, self.launch_deadline(helper)?)
    }

    fn launch_deadline(&self, helper: &Path) -> io::Result<Instant> {
        if !helper.is_absolute() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the terminal helper needs an absolute path"));
        }
        Instant::now()
            .checked_add(self.launch_timeout)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "terminal launch timeout is too large"))
    }

    fn start(&self, helper: &Path, deadline: Instant) -> io::Result<(Pty, Child)> {
        if Instant::now() >= deadline {
            return Err(launch_timeout());
        }
        let (master, slave) = open_pair(deadline)?;
        let pty = Pty::from_master(master)?;
        pty.resize(self.size)?;
        let mut cmd = Command::new(helper);
        cmd.arg(&self.program).arg(self.argv0()).args(&self.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::from(slave));
        if let Some(dir) = &self.cwd {
            cmd.current_dir(dir);
        }
        let mut inner = cmd.spawn()?;
        drop(cmd);
        let settings = self.send_environment(&mut inner, deadline);
        let launched = launch_result(&mut inner, deadline);
        if let Err(error) = launched.and(settings) {
            let _ = inner.kill();
            let _ = inner.wait();
            return Err(error);
        }
        Ok((pty, Child { inner, reaped: false }))
    }

    /// The helper receives environment overrides on its input pipe, so only the target command
    /// gets them. Lengths are native-endian because the helper always runs on the same host.
    fn send_environment(&self, child: &mut std::process::Child, deadline: Instant) -> io::Result<()> {
        let settings = child.stdin.take().ok_or_else(|| io::Error::other("the terminal helper settings pipe is missing"))?;
        let mut settings = LaunchIo::new(settings, Interest::WRITABLE, deadline)?;
        for (key, value) in &self.env {
            write_os_string(&mut settings, key)?;
            match value {
                Some(value) => write_os_string(&mut settings, value)?,
                None => settings.write_all(&u32::MAX.to_ne_bytes())?,
            }
        }
        settings.write_all(&u32::MAX.to_ne_bytes())
    }
}

fn deliver_launch(reply: SyncSender<io::Result<(Pty, Child)>>, result: io::Result<(Pty, Child)>) {
    if let Err(SendError(Ok((_pty, mut child)))) = reply.send(result) {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn launch_timeout() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "the terminal helper did not finish launching in time")
}

fn write_os_string(settings: &mut impl Write, value: &OsStr) -> io::Result<()> {
    let bytes = value.as_bytes();
    let len = u32::try_from(bytes.len()).ok().filter(|&n| n != u32::MAX);
    let len = len.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "terminal environment value is too long"))?;
    settings.write_all(&len.to_ne_bytes())?;
    settings.write_all(bytes)
}

/// The helper sends zero when setup finishes. A successful exec then closes the pipe, whereas
/// a setup or exec failure sends its operating system error before the helper exits.
fn launch_result(child: &mut std::process::Child, deadline: Instant) -> io::Result<()> {
    let response = child.stdout.take().ok_or_else(|| io::Error::other("the terminal helper launch pipe is missing"))?;
    let mut response = LaunchIo::new(response, Interest::READABLE, deadline)?;
    let mut bytes = [0; std::mem::size_of::<i32>()];
    response.read_exact(&mut bytes)?;
    let setup = i32::from_ne_bytes(bytes);
    if setup != 0 {
        return Err(io::Error::from_raw_os_error(setup));
    }
    match response.read_exact(&mut bytes[..1]) {
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
        result => result?,
    }
    response.read_exact(&mut bytes[1..])?;
    let code = i32::from_ne_bytes(bytes);
    if code == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid terminal helper launch response"));
    }
    Err(io::Error::from_raw_os_error(code))
}

/// A single helper pipe. Operations wait for readiness only until the session's shared launch
/// deadline. Starting a session can allocate; the PTY I/O loop never uses this wrapper.
struct LaunchIo<F> {
    fd: F,
    poll: Poll,
    events: Events,
    deadline: Instant,
}

impl<F: AsFd + AsRawFd> LaunchIo<F> {
    fn new(fd: F, interest: Interest, deadline: Instant) -> io::Result<Self> {
        fcntl_setfl(&fd, fcntl_getfl(&fd)? | OFlags::NONBLOCK)?;
        let poll = Poll::new()?;
        poll.registry().register(&mut SourceFd(&fd.as_raw_fd()), Token(0), interest)?;
        Ok(Self { fd, poll, events: Events::with_capacity(1), deadline })
    }
}

impl<F> LaunchIo<F> {
    fn transfer(&mut self, mut operation: impl FnMut(&mut F) -> io::Result<usize>) -> io::Result<usize> {
        loop {
            let remaining = self.deadline.checked_duration_since(Instant::now()).filter(|time| !time.is_zero()).ok_or_else(launch_timeout)?;
            match operation(&mut self.fd) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => match self.poll.poll(&mut self.events, Some(remaining)) {
                    Err(error) if error.kind() != io::ErrorKind::Interrupted => return Err(error),
                    _ => {}
                },
                result => return result,
            }
        }
    }
}

impl<F: Read> Read for LaunchIo<F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.transfer(|fd| fd.read(buf))
    }
}

impl<F: Write> Write for LaunchIo<F> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.transfer(|fd| fd.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.fd.flush()
    }
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"))]
fn open_pair(deadline: Instant) -> io::Result<(OwnedFd, OwnedFd)> {
    use rustix::fs::{Mode, OFlags, open};
    use rustix::pty::{grantpt, unlockpt};

    #[cfg(target_os = "macos")]
    let master = open_macos_master(deadline)?;
    #[cfg(not(target_os = "macos"))]
    let master = {
        use rustix::pty::{OpenptFlags, openpt};

        let _ = deadline;
        openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)?
    };
    grantpt(&master)?;
    unlockpt(&master)?;
    let name = rustix::pty::ptsname(&master, Vec::new())?;
    let slave = open(name.as_c_str(), OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty())?;
    Ok((master, slave))
}

#[cfg(target_os = "macos")]
fn open_macos_master(deadline: Instant) -> io::Result<OwnedFd> {
    use rustix::fs::{Mode, OFlags, open};

    // XNU can return its private retry code when concurrent master opens race for a slot.
    // The terminal-side open and the remaining setup operations still report their first error.
    const EREDRIVEOPEN: i32 = -6;
    let mut retries = 3;
    loop {
        if Instant::now() >= deadline {
            return Err(launch_timeout());
        }
        match open("/dev/ptmx", OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty()) {
            Err(error) if error.raw_os_error() == EREDRIVEOPEN && retries != 0 => {
                retries -= 1;
                let remaining = deadline.saturating_duration_since(Instant::now());
                thread::sleep(remaining.min(Duration::from_millis(1)));
            }
            result => return Ok(result?),
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd")))]
fn open_pair(_deadline: Instant) -> io::Result<(OwnedFd, OwnedFd)> {
    Err(rustix::io::Errno::NOTSUP.into())
}

/// A program started with [`Spawn::spawn`].
///
/// Dropping a `Child` does not stop or reap the program. The caller must collect its status with
/// `wait` or `try_wait`. Closing the last master descriptor hangs up the terminal.
#[derive(Debug)]
pub struct Child {
    inner: std::process::Child,
    reaped: bool,
}

/// The exit of a process that remains waitable.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct ObservedExit {
    /// The program's exit code, or `None` if it was terminated by a signal.
    pub code: Option<i32>,
}

impl Child {
    /// The process id. It is also the id of the program's session and process group.
    pub fn pid(&self) -> u32 {
        self.inner.id()
    }

    /// Observes a completed program without reaping it or releasing its process-group identity.
    ///
    /// The call returns immediately. The caller still has to wait or transfer child cleanup
    /// after it consumes the remaining output or stops the session.
    pub fn observe_exit(&self) -> io::Result<Option<ObservedExit>> {
        if self.reaped {
            return Ok(None);
        }
        #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"))]
        {
            use rustix::process::{WaitId, WaitIdOptions, waitid};
            let id = WaitId::Pid(Pid::from_child(&self.inner));
            let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
            Ok(waitid(id, options)?.map(|status| ObservedExit { code: status.exit_status() }))
        }
        #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd")))]
        Err(io::ErrorKind::Unsupported.into())
    }

    /// The exit status, if the program has ended. It does not block.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = self.inner.try_wait()?;
        self.reaped |= status.is_some();
        Ok(status)
    }

    /// Waits for the program to end. It blocks the calling thread, so call it only once the
    /// program has ended or from a thread whose job is to wait.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.inner.wait()?;
        self.reaped = true;
        Ok(status)
    }

    /// Sends `SIGHUP` to the program's process group. A job in another group does not receive it.
    /// It signals the group even after the program ends, until [`wait`](Self::wait) or
    /// [`try_wait`](Self::try_wait) returns its exit status. After that it sends nothing, so the
    /// signal cannot reach a later process that reuses the id.
    pub fn hangup(&mut self) -> io::Result<()> {
        self.signal_group(Signal::HUP)
    }

    /// Sends `SIGKILL` to the program's process group, including members that survive its exit,
    /// until [`wait`](Self::wait) or [`try_wait`](Self::try_wait) returns its exit status.
    /// After that it sends nothing, so the signal cannot reach a later process that reuses the id.
    pub fn kill(&mut self) -> io::Result<()> {
        self.signal_group(Signal::KILL)
    }

    fn signal_group(&mut self, sig: Signal) -> io::Result<()> {
        if self.reaped {
            return Ok(());
        }
        match rustix::process::kill_process_group(Pid::from_child(&self.inner), sig) {
            // The leader has ended but has not been waited for, and the group is empty.
            Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd")))]
mod tests {
    use std::os::unix::process::CommandExt;

    use super::*;

    #[test]
    fn a_child_started_after_its_caller_leaves_is_reaped() {
        let (master, _slave) = open_pair(Instant::now() + Duration::from_secs(5)).unwrap();
        let terminal = Pty::from_master(master).unwrap();
        let inner = Command::new(FALLBACK_SHELL).arg("-c").arg("exec sleep 5").process_group(0).spawn().unwrap();
        let pid = Pid::from_child(&inner);
        let (reply, caller) = mpsc::sync_channel(0);
        drop(caller);

        deliver_launch(reply, Ok((terminal, Child { inner, reaped: false })));

        assert_eq!(rustix::process::test_kill_process(pid), Err(rustix::io::Errno::SRCH));
    }
}
