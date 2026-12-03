//! Starting a program on a new PTY.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use rustix::process::{Pid, Signal};

use super::pty::{Pty, PtySize};

/// The shell used when `SHELL` does not name one.
pub const FALLBACK_SHELL: &str = "/bin/sh";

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
}

impl Spawn {
    /// Starts `program` with no arguments, not as a login shell.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self { program: program.into(), args: Vec::new(), login: false, cwd: None, env: Vec::new(), size: PtySize::default() }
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

    /// The terminal size the program starts with (24 by 80 unless set).
    pub fn size(mut self, size: PtySize) -> Self {
        self.size = size;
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

    /// Opens a new PTY, sets its size and starts the program on it. The parent keeps only the
    /// master; the terminal side is open only in the child, so the master reads
    /// [`ReadResult::Closed`](crate::ReadResult::Closed) once the child and its jobs have closed
    /// it.
    pub fn spawn(&self) -> io::Result<(Pty, Child)> {
        let (pty, pts) = pty_process::blocking::open().map_err(from_pty_error)?;
        let pty = Pty::from_master(OwnedFd::from(pty))?;
        pty.resize(self.size)?;
        let mut cmd = pty_process::blocking::Command::new(&self.program).args(&self.args).arg0(self.argv0());
        if let Some(dir) = &self.cwd {
            cmd = cmd.current_dir(dir);
        }
        for (key, value) in &self.env {
            cmd = match value {
                Some(v) => cmd.env(key, v),
                None => cmd.env_remove(key),
            };
        }
        let inner = cmd.spawn(pts).map_err(from_pty_error)?;
        Ok((pty, Child { inner, reaped: false }))
    }
}

fn from_pty_error(e: pty_process::Error) -> io::Error {
    match e {
        pty_process::Error::Io(e) => e,
        pty_process::Error::Rustix(e) => e.into(),
    }
}

/// A program started with [`Spawn::spawn`].
///
/// Dropping a `Child` does not stop the program. When the last master descriptor closes, the
/// terminal hangs up and the kernel sends `SIGHUP` to the program's session.
#[derive(Debug)]
pub struct Child {
    inner: std::process::Child,
    reaped: bool,
}

impl Child {
    /// The process id. It is also the id of the program's session and process group.
    pub fn pid(&self) -> u32 {
        self.inner.id()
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

    /// Sends `SIGHUP` to the program's process group, as a terminal does when its window closes.
    /// It signals the group even after the program ends, until [`wait`](Self::wait) or
    /// [`try_wait`](Self::try_wait) returns its exit status. After that it sends nothing, so the
    /// signal cannot reach a later process that reuses the id.
    pub fn hangup(&mut self) -> io::Result<()> {
        self.signal_group(Signal::HUP)
    }

    /// Sends `SIGKILL` to the program's process group, including jobs that survive its exit,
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
