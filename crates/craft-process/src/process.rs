//! Starting, supervising, capturing and stopping a program.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::cancel::{CancelToken, Subscription};
use crate::capture::{Capped, Lines, Stream};
use crate::input_pipe;
use crate::output_pipe::{self, Pipe, ReadOutput, Stop};
use crate::platform::{self, Child, Group};

/// Receives each line of a stream, without its line ending, with invalid UTF-8 replaced. It is
/// called on the stream's reader thread; a panic in it is caught, and the capture goes on.
pub type LineSink = Arc<dyn Fn(&str) + Send + Sync>;

/// The wall-clock deadline when none is set.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
/// The stdout cap when none is set.
pub const DEFAULT_STDOUT_CAP: usize = 16 * 1024 * 1024;
/// The stderr cap when none is set.
pub const DEFAULT_STDERR_CAP: usize = 1024 * 1024;
/// The longest line a line callback gets in one piece when no limit is set.
pub const DEFAULT_MAX_LINE: usize = 1024 * 1024;

/// How long the output pipes may stay open after the run ends before the result is given without
/// waiting for them.
const DRAIN_GRACE: Duration = Duration::from_secs(2);
/// How long cleanup waits for a killed program before a thread of its own reaps it once it exits.
pub(crate) const REAP_GRACE: Duration = Duration::from_secs(5);
/// The longest wait between two checks of the exit status, the cancel token and the deadlines.
const MAX_TICK: Duration = Duration::from_millis(25);
/// The read buffer of each output stream.
const READ_CHUNK: usize = 64 * 1024;

/// What the program's stdin is connected to.
#[derive(Debug, Clone, Default)]
pub enum Stdin {
    /// The null device: a read gets end-of-file at once.
    #[default]
    Null,
    /// These bytes are written from a thread of their own, then the pipe is closed.
    ///
    /// When the program exits before it reads them all, the write fails with a broken pipe and
    /// the thread ends. On Unix that needs `SIGPIPE` ignored in this process, which the Rust
    /// runtime sets at start; a process that restores the default `SIGPIPE` action is killed by
    /// the signal instead. On Unix and Windows the supervisor stops this writer when the run
    /// ends, even when another process still holds the read end.
    Bytes(Vec<u8>),
    /// A pipe the caller writes to, from [`RunningProcess::take_stdin`]. It closes when the caller
    /// drops it, or when [`RunningProcess::wait`] is called while the process still holds it.
    Piped,
}

/// A program to run, set up with builder methods, then started with [`Command::spawn`] or run to
/// the end with [`Command::run`].
#[derive(Clone)]
pub struct Command {
    program: OsString,
    args: Vec<OsString>,
    env: Vec<(OsString, Option<OsString>)>,
    env_clear: bool,
    cwd: Option<PathBuf>,
    stdin: Stdin,
    wall: Duration,
    idle: Option<Duration>,
    stdout_cap: usize,
    stderr_cap: usize,
    max_line: usize,
    cancel: Option<CancelToken>,
    on_stdout: Option<LineSink>,
    on_stderr: Option<LineSink>,
}

impl fmt::Debug for Command {
    /// Shows the program only: arguments can hold prompts and the environment can hold secrets.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Command").field("program", &self.program).field("args", &self.args.len()).field("timeout", &self.wall).finish_non_exhaustive()
    }
}

impl Command {
    /// `program` is a path, or a name that the system looks up on `PATH` when the program starts.
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        Command {
            program: program.as_ref().to_owned(),
            args: Vec::new(),
            env: Vec::new(),
            env_clear: false,
            cwd: None,
            stdin: Stdin::Null,
            wall: DEFAULT_TIMEOUT,
            idle: None,
            stdout_cap: DEFAULT_STDOUT_CAP,
            stderr_cap: DEFAULT_STDERR_CAP,
            max_line: DEFAULT_MAX_LINE,
            cancel: None,
            on_stdout: None,
            on_stderr: None,
        }
    }

    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_owned());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args.extend(args.into_iter().map(|a| a.as_ref().to_owned()));
        self
    }

    /// Sets an environment variable for the program.
    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.env.push((key.as_ref().to_owned(), Some(value.as_ref().to_owned())));
        self
    }

    /// Removes an environment variable for the program.
    pub fn env_remove(mut self, key: impl AsRef<OsStr>) -> Self {
        self.env.push((key.as_ref().to_owned(), None));
        self
    }

    /// Starts the program with an empty environment, to which [`Command::env`] adds.
    pub fn env_clear(mut self) -> Self {
        self.env_clear = true;
        self
    }

    pub fn current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    pub fn stdin(mut self, stdin: Stdin) -> Self {
        self.stdin = stdin;
        self
    }

    /// [`Stdin::Bytes`].
    pub fn stdin_bytes(self, bytes: impl Into<Vec<u8>>) -> Self {
        self.stdin(Stdin::Bytes(bytes.into()))
    }

    /// The wall-clock deadline of the whole run, counted from just before the program is started.
    /// It is checked once the program has started, so it does not cut a slow start short. A program
    /// that has exited by the time of a check gives [`End::Exited`] even past the deadline.
    pub fn timeout(mut self, deadline: Duration) -> Self {
        self.wall = deadline;
        self
    }

    /// Stops the run when the program writes nothing to stdout or stderr for this long.
    /// A line callback in progress pauses the idle check. The idle interval starts again
    /// when the callback finishes, and the wall-clock deadline still applies.
    pub fn idle_timeout(mut self, quiet: Duration) -> Self {
        self.idle = Some(quiet);
        self
    }

    /// The most bytes of stdout kept from the start of the stream.
    pub fn stdout_cap(mut self, bytes: usize) -> Self {
        self.stdout_cap = bytes;
        self
    }

    /// The most bytes of stderr kept from the start of the stream.
    pub fn stderr_cap(mut self, bytes: usize) -> Self {
        self.stderr_cap = bytes;
        self
    }

    /// The longest line a line callback gets in one piece; a longer line arrives in pieces of at
    /// most this length, cut before a UTF-8 character that would cross it. Values below 4, the
    /// length of the longest UTF-8 character, count as 4.
    pub fn max_line(mut self, bytes: usize) -> Self {
        self.max_line = bytes;
        self
    }

    /// Stops the run once `token` is canceled.
    pub fn cancel(mut self, token: CancelToken) -> Self {
        self.cancel = Some(token);
        self
    }

    /// Calls `sink` with each line of stdout. The output is still captured up to the cap.
    ///
    /// `sink` runs on the stdout reader thread, which reads no more of the stream until it
    /// returns. A slow `sink` slows a program that writes more than the pipe holds. After the run
    /// ends, the reader can capture the remaining output if `sink` returns within the 2 s drain
    /// grace. If the grace expires before the reader gets back to the pipe, the unread output is
    /// lost and [`Output::streams_closed`] can be false.
    ///
    /// No call is admitted once the result is being made. A call admitted before then has until
    /// the end of the 2 s grace for the output pipes to return; a call still running then, or
    /// admitted on a reader thread that the system has not run since, can run after the result.
    /// `sink` is dropped only when the stdout reader ends, which can be after the result when a
    /// process outside the group holds the pipe.
    pub fn on_stdout_line(mut self, sink: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.on_stdout = Some(Arc::new(sink));
        self
    }

    /// Calls `sink` with each line of stderr, as [`Command::on_stdout_line`] does for stdout.
    pub fn on_stderr_line(mut self, sink: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.on_stderr = Some(Arc::new(sink));
        self
    }

    /// Starts the program and blocks until the run ends. A program that exits with a failure
    /// status, or that a deadline or a cancel stops, is an `Ok` [`Output`]; its [`Output::end`]
    /// says how the run ended.
    pub fn run(self) -> Result<Output, Error> {
        self.spawn()?.wait()
    }

    /// Starts the program synchronously, then returns while the supervisor and readers watch it.
    /// Start it from a worker when a slow operating-system launch would block the UI.
    pub fn spawn(mut self) -> Result<RunningProcess, Error> {
        let mut cmd = std::process::Command::new(&self.program);
        cmd.args(&self.args);
        if self.env_clear {
            cmd.env_clear();
        }
        for (key, value) in &self.env {
            match value {
                Some(value) => cmd.env(key, value),
                None => cmd.env_remove(key),
            };
        }
        if let Some(dir) = &self.cwd {
            cmd.current_dir(dir);
        }
        cmd.stdin(match self.stdin {
            Stdin::Null => Stdio::null(),
            Stdin::Bytes(_) | Stdin::Piped => Stdio::piped(),
        });
        #[cfg(not(windows))]
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        // The time it takes to start the program and group it counts against the wall-clock deadline.
        let start = Instant::now();
        #[cfg(windows)]
        let launched = platform::launch(cmd, self.env_clear, !matches!(self.stdin, Stdin::Null));
        #[cfg(not(windows))]
        let launched = platform::launch(cmd);
        let (mut child, mut group, mut pipes) = launched.map_err(|e| Error::start(&self.program, e))?;

        let pid = child.id();
        // The idle deadline counts from here, so a slow start does not use it up.
        let activity = self.idle.map(|_| Arc::new(AtomicU64::new(nanos(start.elapsed()))));
        let finished = Arc::new(AtomicBool::new(false));
        let (events_tx, events_rx) = mpsc::channel();
        let gate = Arc::new(Gate::new(events_tx.clone()));
        let out = Arc::new(Mutex::new(Capped::new(self.stdout_cap)));
        let err = Arc::new(Mutex::new(Capped::new(self.stderr_cap)));
        let stdin = std::mem::take(&mut self.stdin);
        let mut readers = [None, None];
        let mut input_stop = None;
        let user_stdin = (|| -> io::Result<Option<ChildStdin>> {
            if let Some(pipe) = pipes.stdout.take() {
                let sink = self.on_stdout.take().map(|s| (s, self.max_line));
                let reader = Reader {
                    buf: out.clone(),
                    sink,
                    activity: activity.clone(),
                    start,
                    finished: finished.clone(),
                    gate: gate.clone(),
                    events: events_tx.clone(),
                };
                readers[0] = Some(spawn_reader("craft-process-stdout", pipe, reader)?);
            }
            if let Some(pipe) = pipes.stderr.take() {
                let sink = self.on_stderr.take().map(|s| (s, self.max_line));
                let reader = Reader {
                    buf: err.clone(),
                    sink,
                    activity: activity.clone(),
                    start,
                    finished: finished.clone(),
                    gate: gate.clone(),
                    events: events_tx.clone(),
                };
                readers[1] = Some(spawn_reader("craft-process-stderr", pipe, reader)?);
            }
            let mut user_stdin = None;
            match stdin {
                Stdin::Bytes(bytes) if bytes.is_empty() => {
                    // Close the input pipe directly so the child reads EOF without starting a writer.
                    drop(pipes.stdin.take());
                }
                Stdin::Bytes(bytes) => {
                    if let Some(pipe) = pipes.stdin.take() {
                        input_stop = Some(input_pipe::spawn(pipe, bytes)?);
                    }
                }
                Stdin::Piped => user_stdin = pipes.stdin.take(),
                Stdin::Null => {}
            }
            Ok(user_stdin)
        })();
        let user_stdin = match user_stdin {
            Ok(started) => started,
            Err(e) => {
                // A reader that did start ends with the run: it keeps and delivers nothing more.
                gate.stop_admitting();
                finished.store(true, Ordering::Release);
                drop(readers);
                group.kill(&mut child);
                release(child);
                return Err(Error::new(ErrorKind::Thread, &self.program, Some(e)));
            }
        };

        let (result_tx, result_rx) = mpsc::channel();
        let supervisor = Supervisor {
            child: Some(child),
            group,
            program: self.program.clone(),
            start,
            wall: self.wall,
            idle: self.idle.zip(activity),
            cancel: self.cancel.take().map(|token| token.subscribe(events_tx.clone())),
            input_stop,
            events: events_rx,
            open: readers.iter().flatten().count(),
            streams_complete: true,
            finished,
            gate,
            readers,
            out,
            err,
        };
        // When the thread cannot start, the closure and the supervisor in it are dropped, and the
        // supervisor's `Drop` stops the program.
        thread::Builder::new()
            .name("craft-process-supervisor".to_owned())
            .spawn(move || {
                let mut supervisor = supervisor;
                let _ = result_tx.send(supervisor.run());
            })
            .map_err(|e| Error::new(ErrorKind::Thread, &self.program, Some(e)))?;
        Ok(RunningProcess {
            pid,
            program: self.program,
            stdin: user_stdin,
            control: events_tx,
            kill_sent: AtomicBool::new(false),
            results: result_rx,
            result: None,
        })
    }
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The program exited, with this status.
    Exited(ExitStatus),
    /// The wall-clock deadline passed.
    TimedOut,
    /// The program wrote nothing for the idle deadline.
    Idle,
    /// The cancel token was canceled.
    Canceled,
    /// [`RunningProcess::kill`] was called, or the [`RunningProcess`] was dropped.
    Killed,
}

/// What a run produced.
#[derive(Debug, Clone)]
pub struct Output {
    pub end: End,
    pub stdout: Stream,
    pub stderr: Stream,
    /// Whether both output pipes had been read to their end when the result was made. A pipe is
    /// incomplete if reading failed, another process holds it open, or a line callback delayed
    /// its reader past the 2 s drain grace. The result holds the bytes read up to that point.
    pub streams_closed: bool,
    /// From the start to the end of the run.
    pub duration: Duration,
}

impl Output {
    /// Whether the program exited with a success status.
    pub fn success(&self) -> bool {
        matches!(self.end, End::Exited(status) if status.success())
    }

    /// The exit code, when the program exited with one.
    pub fn code(&self) -> Option<i32> {
        match self.end {
            End::Exited(status) => status.code(),
            _ => None,
        }
    }
}

/// What kind of failure an [`Error`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The program, or something the system needs to start it, was not found.
    NotFound,
    /// The system refused to start the program.
    PermissionDenied,
    /// The program could not be started for another reason, or could not be put in a group.
    Start,
    /// A thread to supervise the run could not be started; the program was stopped.
    Thread,
    /// The system could not say whether the program was still running; it was stopped.
    Wait,
    /// The supervisor ended without a result.
    Lost,
}

/// A run that failed to start or to be supervised. A program that ran and failed is an
/// [`Output`], not an error.
///
/// `Display` gives an English message for logs; a caller that shows the failure to a person maps
/// [`Error::kind`] to its own translated text.
#[derive(Debug)]
pub struct Error {
    kind: ErrorKind,
    program: OsString,
    source: Option<io::Error>,
}

impl Error {
    fn new(kind: ErrorKind, program: &OsStr, source: Option<io::Error>) -> Self {
        Error { kind, program: program.to_owned(), source }
    }

    fn start(program: &OsStr, e: io::Error) -> Self {
        let kind = match e.kind() {
            io::ErrorKind::NotFound => ErrorKind::NotFound,
            io::ErrorKind::PermissionDenied => ErrorKind::PermissionDenied,
            _ => ErrorKind::Start,
        };
        Error::new(kind, program, Some(e))
    }

    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The program as the [`Command`] named it.
    pub fn program(&self) -> &OsStr {
        &self.program
    }

    /// The system error, when there is one.
    pub fn io_error(&self) -> Option<&io::Error> {
        self.source.as_ref()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let program = Path::new(&self.program).display();
        match self.kind {
            ErrorKind::NotFound => write!(f, "`{program}` was not found")?,
            ErrorKind::PermissionDenied => write!(f, "`{program}` could not be started: permission denied")?,
            ErrorKind::Start => write!(f, "`{program}` could not be started")?,
            ErrorKind::Thread => write!(f, "no thread could be started to supervise `{program}`")?,
            ErrorKind::Wait => write!(f, "lost track of whether `{program}` is running")?,
            ErrorKind::Lost => write!(f, "the supervisor of `{program}` ended without a result")?,
        }
        match &self.source {
            Some(e) => write!(f, ": {e}"),
            None => Ok(()),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_ref().map(|e| e as _)
    }
}

/// What the readers, [`RunningProcess`] and cancellation subscriptions tell the supervisor.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Event {
    Kill,
    TokenCanceled,
    /// A reader stopped, with a flag indicating whether it reached EOF.
    Closed {
        complete: bool,
    },
    /// The last admitted callback returned after the gate closed.
    CallsDone,
}

/// A started program. Dropping it stops the program and everything it started.
pub struct RunningProcess {
    pid: u32,
    program: OsString,
    stdin: Option<ChildStdin>,
    control: Sender<Event>,
    /// Whether a kill has been sent on `control`.
    kill_sent: AtomicBool,
    results: Receiver<Result<Output, Error>>,
    result: Option<Result<Output, Error>>,
}

impl fmt::Debug for RunningProcess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunningProcess").field("pid", &self.pid).field("program", &self.program).finish_non_exhaustive()
    }
}

impl RunningProcess {
    /// The program's process id, which on Unix is also the id of its process group.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// The stdin pipe of a program started with [`Stdin::Piped`], once. Dropping it closes stdin.
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.stdin.take()
    }

    /// Asks the supervisor to stop the program and everything it started. It returns at once;
    /// the result then has [`End::Killed`], unless the program had already exited.
    pub fn kill(&self) {
        request_kill(&self.kill_sent, &self.control);
    }

    /// The result once the run has ended, without blocking.
    pub fn try_result(&mut self) -> Option<&Result<Output, Error>> {
        if self.result.is_none() {
            self.result = match self.results.try_recv() {
                Ok(r) => Some(r),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err(self.lost())),
            };
        }
        self.result.as_ref()
    }

    /// The result once the run has ended, blocking for at most `limit`.
    pub fn wait_timeout(&mut self, limit: Duration) -> Option<&Result<Output, Error>> {
        if self.result.is_none() {
            self.result = match self.results.recv_timeout(limit) {
                Ok(r) => Some(r),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => Some(Err(self.lost())),
            };
        }
        self.result.as_ref()
    }

    /// Closes stdin if it was not taken, and blocks until the run ends. The deadlines still apply.
    pub fn wait(mut self) -> Result<Output, Error> {
        self.stdin = None;
        if let Some(result) = self.result.take() {
            return result;
        }
        self.results.recv().unwrap_or_else(|_| Err(self.lost()))
    }

    fn lost(&self) -> Error {
        Error::new(ErrorKind::Lost, &self.program, None)
    }
}

impl Drop for RunningProcess {
    fn drop(&mut self) {
        request_kill(&self.kill_sent, &self.control);
    }
}

/// Sends the supervisor one [`Event::Kill`], however often it is called, so the control channel
/// holds at most one kill, one token cancellation, one [`Event::Closed`] for each reader and
/// one [`Event::CallsDone`].
fn request_kill(sent: &AtomicBool, control: &Sender<Event>) {
    if !sent.swap(true, Ordering::Relaxed) {
        let _ = control.send(Event::Kill);
    }
}

/// Watches one run on its own thread, then stops the group and collects the output.
struct Supervisor {
    child: Option<Child>,
    group: Group,
    program: OsString,
    start: Instant,
    wall: Duration,
    idle: Option<(Duration, Arc<AtomicU64>)>,
    cancel: Option<Subscription>,
    events: Receiver<Event>,
    input_stop: Option<Stop>,
    /// Readers that have not reported the end of their pipe.
    open: usize,
    /// Whether every reader that has stopped reached EOF.
    streams_complete: bool,
    /// Set once the result is made; a reader still running then discards what it reads.
    finished: Arc<AtomicBool>,
    /// Admits line callback calls until the result is made.
    gate: Arc<Gate>,
    readers: [Option<OutputReader>; 2],
    out: Arc<Mutex<Capped>>,
    err: Arc<Mutex<Capped>>,
}

impl Supervisor {
    fn run(&mut self) -> Result<Output, Error> {
        let result = self.collect();
        if result.is_err() {
            // A run that ends in an error skips the drain: its readers keep and deliver nothing more.
            self.stop_capture();
        }
        result
    }

    fn collect(&mut self) -> Result<Output, Error> {
        let end = self.watch();
        self.input_stop = None;
        // However the run ended, nothing in the group may outlive it or hold its pipes.
        let status = self.child.take().and_then(|mut child| {
            self.group.kill(&mut child);
            reap(child)
        });
        let end = match end.map_err(|e| Error::new(ErrorKind::Wait, &self.program, Some(e)))? {
            Some(end) => end,
            // The program exited by itself; its status comes from the reap after the group kill.
            None => End::Exited(status.ok_or_else(|| Error::new(ErrorKind::Wait, &self.program, None))?),
        };
        let streams_closed = self.drain();
        Ok(Output { end, stdout: take(&self.out), stderr: take(&self.err), streams_closed, duration: self.start.elapsed() })
    }

    /// Returns no stop reason when the program has exited; cleanup collects its status.
    fn watch(&mut self) -> io::Result<Option<End>> {
        let child = self.child.as_mut().ok_or_else(|| io::Error::other("program was already reaped"))?;
        let mut tick = Duration::from_millis(1);
        let mut killed = false;
        loop {
            if self.group.has_exited(child)? {
                return Ok(None);
            }
            if killed {
                return Ok(Some(End::Killed));
            }
            if self.cancel.as_ref().is_some_and(Subscription::is_canceled) {
                return Ok(Some(End::Canceled));
            }
            let elapsed = self.start.elapsed();
            let Some(left) = self.wall.checked_sub(elapsed).filter(|d| !d.is_zero()) else {
                return Ok(Some(End::TimedOut));
            };
            let mut wait = tick.min(left);
            if let Some((idle, activity)) = &self.idle
                && !self.gate.has_active_calls()
            {
                let Some(idle_left) = idle.checked_sub(quiet_for(activity, elapsed)).filter(|d| !d.is_zero()) else {
                    return Ok(Some(End::Idle));
                };
                wait = wait.min(idle_left);
            }
            match self.events.recv_timeout(wait) {
                Ok(Event::Kill) | Err(RecvTimeoutError::Disconnected) => killed = true,
                Ok(Event::Closed { complete }) => {
                    self.open = self.open.saturating_sub(1);
                    self.streams_complete &= complete;
                    // A closed pipe usually means the program is exiting: look again soon.
                    tick = Duration::from_millis(1);
                }
                Ok(Event::CallsDone | Event::TokenCanceled) => {}
                Err(RecvTimeoutError::Timeout) => tick = (tick * 2).min(MAX_TICK),
            }
        }
    }

    /// Waits up to [`DRAIN_GRACE`] for the readers to reach the end of their pipes, and says
    /// whether they all did.
    fn drain(&mut self) -> bool {
        let deadline = Instant::now() + DRAIN_GRACE;
        while self.open > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match self.events.recv_timeout(left) {
                Ok(Event::Closed { complete }) => {
                    self.open = self.open.saturating_sub(1);
                    self.streams_complete &= complete;
                }
                Ok(Event::Kill | Event::CallsDone | Event::TokenCanceled) => {}
                Err(_) => break,
            }
        }
        // Interrupt pending reads. Already admitted callbacks have until the drain deadline.
        self.stop_capture();
        self.gate.close(deadline, |left| {
            let event = self.events.recv_timeout(left);
            if let Ok(Event::Closed { complete }) = &event {
                self.open = self.open.saturating_sub(1);
                self.streams_complete &= *complete;
            }
            event
        });
        for reader in std::mem::take(&mut self.readers).into_iter().flatten() {
            if reader.thread.is_finished() {
                let _ = reader.thread.join();
            }
        }
        self.open == 0 && self.streams_complete
    }

    fn stop_capture(&mut self) {
        self.gate.stop_admitting();
        self.finished.store(true, Ordering::Release);
        for reader in self.readers.iter_mut().flatten() {
            reader.stop = None;
        }
    }
}

impl Drop for Supervisor {
    /// Runs on the caller's thread when the supervisor thread could not start, so it does not
    /// wait out the grace: a killed program not yet gone goes to [`reap_later`].
    fn drop(&mut self) {
        self.input_stop = None;
        if let Some(mut child) = self.child.take() {
            self.stop_capture();
            self.group.kill(&mut child);
            release(child);
        }
    }
}

/// Waits up to [`REAP_GRACE`] for a killed program and returns its exit status if reaped. Otherwise,
/// [`reap_later`] reaps it once it exits.
fn reap(mut child: Child) -> Option<ExitStatus> {
    let deadline = Instant::now() + REAP_GRACE;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = reap_later(child);
                return None;
            }
        }
    }
}

/// Reaps a killed program now if it is already gone, and otherwise with [`reap_later`], without the
/// grace wait of [`reap`]. The spawn error paths use it, since they run on the caller's thread.
fn release(mut child: Child) {
    if !matches!(child.try_wait(), Ok(Some(_))) {
        let _ = reap_later(child);
    }
}

/// Reaps a program once it exits on a thread of its own. When that thread cannot be started, it
/// waits for the program on the calling thread instead, so the program is never left unreaped; a
/// killed program is normally gone by then.
fn reap_later(child: Child) -> Option<JoinHandle<io::Result<ExitStatus>>> {
    let slot = Arc::new(Mutex::new(Some(child)));
    let theirs = slot.clone();
    let reaper = thread::Builder::new().name("craft-process-reaper".to_owned()).spawn(move || match take_child(&theirs) {
        Some(mut child) => child.wait(),
        None => Err(io::Error::other("program was already reaped")),
    });
    match reaper {
        Ok(handle) => Some(handle),
        // The closure, and its handle on the slot, was dropped with the failed start.
        Err(_) => {
            if let Some(mut child) = take_child(&slot) {
                let _ = child.wait();
            }
            None
        }
    }
}

fn take_child(slot: &Mutex<Option<Child>>) -> Option<Child> {
    slot.lock().unwrap_or_else(PoisonError::into_inner).take()
}

fn take(buf: &Mutex<Capped>) -> Stream {
    buf.lock().unwrap_or_else(PoisonError::into_inner).take()
}

fn nanos(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

/// What one output stream's reader thread shares with the run.
struct Reader {
    buf: Arc<Mutex<Capped>>,
    sink: Option<(LineSink, usize)>,
    activity: Option<Arc<AtomicU64>>,
    start: Instant,
    finished: Arc<AtomicBool>,
    gate: Arc<Gate>,
    events: Sender<Event>,
}

impl Reader {
    fn note_activity(&self) {
        if let Some(activity) = &self.activity {
            note_activity(activity, self.start.elapsed());
        }
    }
}

/// Admits line callbacks until the result is being made.
struct Gate {
    /// The high bit marks closure. The other bits count admitted calls that have not returned.
    state: AtomicUsize,
    events: Sender<Event>,
}

impl Gate {
    const CLOSED: usize = 1 << (usize::BITS - 1);

    fn new(events: Sender<Event>) -> Self {
        Self { state: AtomicUsize::new(0), events }
    }

    /// Runs `call` unless the gate is closed, and says whether it ran. `call` must not unwind.
    fn run(&self, call: impl FnOnce()) -> bool {
        let mut state = self.state.load(Ordering::Relaxed);
        loop {
            if state & Self::CLOSED != 0 {
                return false;
            }
            match self.state.compare_exchange_weak(state, state + 1, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(current) => state = current,
            }
        }
        call();
        if self.state.fetch_sub(1, Ordering::Release) == (Self::CLOSED | 1) {
            let _ = self.events.send(Event::CallsDone);
        }
        true
    }

    fn stop_admitting(&self) {
        self.state.fetch_or(Self::CLOSED, Ordering::Relaxed);
    }

    fn has_active_calls(&self) -> bool {
        self.state.load(Ordering::Acquire) & !Self::CLOSED != 0
    }

    /// Admits no more calls, then waits until `deadline` for the calls already admitted to return.
    /// Returns whether all admitted calls have returned.
    fn close(&self, deadline: Instant, mut recv_event: impl FnMut(Duration) -> Result<Event, RecvTimeoutError>) -> bool {
        self.stop_admitting();
        while self.state.load(Ordering::Acquire) != Self::CLOSED {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            match recv_event(left) {
                Ok(Event::CallsDone) => return true,
                Ok(Event::Closed { .. } | Event::Kill | Event::TokenCanceled) => {}
                Err(_) => return self.state.load(Ordering::Acquire) == Self::CLOSED,
            }
        }
        true
    }
}

struct OutputReader {
    stop: Option<Stop>,
    thread: JoinHandle<()>,
}

fn spawn_reader(name: &str, pipe: Pipe, reader: Reader) -> io::Result<OutputReader> {
    let (prepared, stop) = output_pipe::prepare(pipe)?;
    let thread = thread::Builder::new().name(name.to_owned()).spawn(move || match prepared.open() {
        Ok(pipe) => read_stream(pipe, reader),
        Err(_) => {
            let _ = reader.events.send(Event::Closed { complete: false });
        }
    })?;
    Ok(OutputReader { stop: Some(stop), thread })
}

/// Reads `pipe` into the stream's buffer and line callback until EOF or capture stops.
fn read_stream<R: ReadOutput>(mut pipe: R, reader: Reader) {
    let mut chunk = vec![0u8; READ_CHUNK];
    let mut lines = reader.sink.as_ref().map(|(_, max)| Lines::new(*max));
    let complete = loop {
        let n = match pipe.read_output(&mut chunk) {
            Ok(0) => break true,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break false,
        };
        if reader.finished.load(Ordering::Acquire) {
            lines = None;
            break false;
        }
        reader.note_activity();
        let data = chunk.get(..n).unwrap_or_default();
        reader.buf.lock().unwrap_or_else(PoisonError::into_inner).push(data);
        if let (Some((sink, max)), Some(lines)) = (&reader.sink, &mut lines) {
            lines.feed(data, &mut |line| deliver(&reader, sink, *max, line));
        }
    };
    if let (Some((sink, max)), Some(lines)) = (&reader.sink, &mut lines) {
        lines.finish(&mut |line| deliver(&reader, sink, *max, line));
    }
    drop(pipe);
    let _ = reader.events.send(Event::Closed { complete });
}

/// Records output at `at` after the start, in nanoseconds. The two readers record at once, so the
/// value only moves forward: a reader that took its time earlier and records later does not move
/// it back.
fn note_activity(activity: &AtomicU64, at: Duration) {
    activity.fetch_max(nanos(at), Ordering::Relaxed);
}

/// How long the program has written nothing, at `elapsed` after the start.
fn quiet_for(activity: &AtomicU64, elapsed: Duration) -> Duration {
    elapsed.saturating_sub(Duration::from_nanos(activity.load(Ordering::Relaxed)))
}

/// Calls `sink` with `line` if `gate` admits the call, catching a panic in it.
fn deliver(reader: &Reader, sink: &LineSink, max: usize, line: &[u8]) {
    let text = String::from_utf8_lossy(line);
    let mut remaining = text.as_ref();
    loop {
        let (piece, rest) = remaining.split_at(remaining.floor_char_boundary(max.max(4)));
        if !reader.gate.run(|| {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| sink(piece)));
            reader.note_activity();
        }) || rest.is_empty()
        {
            break;
        }
        remaining = rest;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    #[cfg(unix)]
    fn a_program_handed_to_the_reaper_is_reaped_once_it_exits() {
        let mut child = std::process::Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let reaper = reap_later(child).unwrap();
        assert!(!reaper.is_finished());
        drop(stdin);
        assert!(reaper.join().unwrap().unwrap().success());
    }

    #[test]
    fn a_reader_left_running_after_the_result_keeps_and_delivers_nothing() {
        let buf = Arc::new(Mutex::new(Capped::new(1024)));
        let calls = Arc::new(AtomicU64::new(0));
        let counted = calls.clone();
        let sink: LineSink = Arc::new(move |_| {
            counted.fetch_add(1, Ordering::Relaxed);
        });
        let (events, closed) = mpsc::channel();
        let reader = Reader {
            buf: buf.clone(),
            sink: Some((sink, DEFAULT_MAX_LINE)),
            activity: None,
            start: Instant::now(),
            finished: Arc::new(AtomicBool::new(true)),
            gate: Arc::new(Gate::new(events.clone())),
            events,
        };
        read_stream(&b"late\nline"[..], reader);
        assert_eq!(take(&buf).total, 0);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert!(matches!(closed.try_recv(), Ok(Event::Closed { complete: false })));
    }

    #[test]
    fn a_result_made_during_a_callback_stops_the_rest_of_the_read() {
        let (events, closed) = mpsc::channel();
        let gate = Arc::new(Gate::new(events.clone()));
        let calls = Arc::new(AtomicU64::new(0));
        let (counted, during) = (calls.clone(), gate.clone());
        let sink: LineSink = Arc::new(move |_| {
            counted.fetch_add(1, Ordering::Relaxed);
            during.close(Instant::now(), |_| Err(RecvTimeoutError::Timeout));
        });
        let reader = Reader {
            buf: Arc::new(Mutex::new(Capped::new(1024))),
            sink: Some((sink, DEFAULT_MAX_LINE)),
            activity: None,
            start: Instant::now(),
            finished: Arc::new(AtomicBool::new(false)),
            gate,
            events,
        };
        read_stream(&b"one\ntwo\nthree"[..], reader);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(matches!(closed.try_recv(), Ok(Event::CallsDone)));
        assert!(matches!(closed.try_recv(), Ok(Event::Closed { complete: true })));
    }

    #[test]
    fn a_pipe_read_failure_is_not_eof() {
        struct FailedRead;

        impl Read for FailedRead {
            fn read(&mut self, _bytes: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }

        let (events, closed) = mpsc::channel();
        let reader = Reader {
            buf: Arc::new(Mutex::new(Capped::new(1024))),
            sink: None,
            activity: None,
            start: Instant::now(),
            finished: Arc::new(AtomicBool::new(false)),
            gate: Arc::new(Gate::new(events.clone())),
            events,
        };
        read_stream(FailedRead, reader);
        assert!(matches!(closed.try_recv(), Ok(Event::Closed { complete: false })));
    }

    #[test]
    fn replacement_characters_stay_within_the_callback_limit() {
        let received = Arc::new(Mutex::new(Vec::new()));
        let captured = received.clone();
        let sink: LineSink = Arc::new(move |text| captured.lock().unwrap().push(text.to_owned()));
        let (events, _closed) = mpsc::channel();
        let reader = Reader {
            buf: Arc::new(Mutex::new(Capped::new(1024))),
            sink: Some((sink, 4)),
            activity: None,
            start: Instant::now(),
            finished: Arc::new(AtomicBool::new(false)),
            gate: Arc::new(Gate::new(events.clone())),
            events,
        };
        read_stream(&b"\xff\xff\xff\xff\n"[..], reader);
        assert_eq!(*received.lock().unwrap(), ["\u{fffd}", "\u{fffd}", "\u{fffd}", "\u{fffd}"]);
    }

    #[test]
    fn no_call_is_admitted_once_the_gate_closes() {
        let (events, received) = mpsc::channel();
        let gate = Gate::new(events);
        assert!(gate.close(Instant::now(), |left| received.recv_timeout(left)));
        let mut called = false;
        assert!(!gate.run(|| called = true));
        assert!(!called);
    }

    #[test]
    fn a_call_running_when_the_gate_closes_is_reported_and_new_ones_are_refused() {
        let (events, received) = mpsc::channel();
        let gate = Arc::new(Gate::new(events));
        let (admitted_tx, admitted) = mpsc::channel();
        let (release_tx, release) = mpsc::channel::<()>();
        let caller = {
            let gate = gate.clone();
            thread::spawn(move || {
                gate.run(|| {
                    let _ = admitted_tx.send(());
                    let _ = release.recv();
                })
            })
        };
        admitted.recv().unwrap();
        assert!(!gate.close(Instant::now(), |left| received.recv_timeout(left)), "a call is still running");
        assert!(!gate.run(|| {}));
        drop(release_tx);
        assert!(caller.join().unwrap());
        assert!(gate.close(Instant::now(), |left| received.recv_timeout(left)));
    }

    #[test]
    fn closing_the_gate_waits_for_a_call_admitted_before_it() {
        let (events, received) = mpsc::channel();
        let gate = Arc::new(Gate::new(events));
        let (admitted_tx, admitted) = mpsc::channel();
        let (release_tx, release) = mpsc::channel::<()>();
        let caller = {
            let gate = gate.clone();
            thread::spawn(move || {
                gate.run(|| {
                    let _ = admitted_tx.send(());
                    let _ = release.recv();
                })
            })
        };
        admitted.recv().unwrap();
        assert!(gate.has_active_calls());
        let mut caller = Some(caller);
        assert!(gate.close(Instant::now() + Duration::from_secs(3600), |_| {
            assert!(!gate.run(|| {}));
            release_tx.send(()).unwrap();
            assert!(caller.take().unwrap().join().unwrap());
            let event = received.recv_timeout(Duration::ZERO);
            assert!(matches!(event, Ok(Event::CallsDone)));
            event
        }));
        assert!(caller.is_none());
        assert!(!gate.has_active_calls());
        assert!(matches!(received.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn repeated_kills_send_the_supervisor_one_event() {
        let (tx, rx) = mpsc::channel();
        let sent = AtomicBool::new(false);
        for _ in 0..1000 {
            request_kill(&sent, &tx);
        }
        drop(tx);
        assert_eq!(rx.iter().count(), 1);
    }

    #[test]
    fn a_late_record_of_older_output_does_not_move_activity_back() {
        let activity = AtomicU64::new(0);
        note_activity(&activity, Duration::from_millis(900));
        note_activity(&activity, Duration::from_millis(400));
        assert_eq!(quiet_for(&activity, Duration::from_millis(1000)), Duration::from_millis(100));
    }

    #[test]
    fn quiet_time_is_not_rounded_up_to_whole_milliseconds() {
        let activity = AtomicU64::new(0);
        note_activity(&activity, Duration::from_micros(10_900));
        assert!(quiet_for(&activity, Duration::from_millis(11)) < Duration::from_millis(1));
    }
}
