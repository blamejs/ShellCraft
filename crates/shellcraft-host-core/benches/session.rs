//! A native input and screen round trip through a packaged PTY helper.

#[cfg(any(unix, windows))]
#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &stats_alloc::INSTRUMENTED_SYSTEM;

#[cfg(unix)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    unix::run()
}

#[cfg(windows)]
#[path = "session/windows.rs"]
mod windows;

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    windows::run()
}

#[cfg(not(any(unix, windows)))]
fn main() {}

#[cfg(unix)]
mod unix {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, Instant};

    use craft_pty::{FALLBACK_SHELL, Spawn};
    use shellcraft_host_core::InProcessSession;
    use shellcraft_proto::session::{InputRejected, ScreenCell, ScreenSize, SessionEnd, SessionId, SessionPhase, SessionProgress, TerminalSession};
    use stats_alloc::Region;

    const DEADLINE: Duration = Duration::from_secs(5);

    pub fn run() -> Result<(), Box<dyn std::error::Error>> {
        let samples = if std::env::args_os().any(|arg| arg == "--quick") { 32 } else { 256 };
        let helper = pty_helper()?;
        let id = "40fd6499-7058-4776-99fe-bc11ec342166".parse::<SessionId>()?;
        round_trips(id, &helper, samples)?;
        late_output(id, &helper)?;
        close_output_before_exit(id, &helper)?;
        Ok(())
    }

    fn round_trips(id: SessionId, helper: &Path, samples: u32) -> io::Result<()> {
        let spawn = Spawn::new(FALLBACK_SHELL)
            .arg("-c")
            .arg("[ \"$TERM\" = dumb ] && [ -z \"$COLORTERM\" ] || exit 1; stty -echo; printf 'ready\n'; while IFS= read -r line; do [ \"$line\" = done ] && exit 7; printf '\rinput:%s' \"$line\"; done");
        let mut session = launch(id, spawn, helper)?;
        let oversized = [b'x'; (64 * 1024) + 1];
        if session.queue_input(&oversized) != Err(InputRejected::TooLarge { limit: 64 * 1024 }) {
            return Err(io::Error::other("an oversized input event was not rejected separately"));
        }
        let region = Region::new(super::GLOBAL);
        poll_until(&mut session, Duration::ZERO, |session, _| shows(session, 0, "ready"))?;
        session.clear_row_damage();
        let start = Instant::now();
        for sample in 0..samples {
            let (input, reply): (&[u8], &str) = if sample % 2 == 0 { (b"hello\n", "input:hello") } else { (b"world\n", "input:world") };
            session.queue_input(input).map_err(|_| io::Error::other("terminal did not accept a short input line"))?;
            poll_until(&mut session, Duration::ZERO, |session, _| shows(session, 1, reply))?;
            if !session.changed_rows().eq([1]) {
                return Err(io::Error::other("terminal row damage did not match the reply"));
            }
            session.clear_row_damage();
        }
        let mean = start.elapsed() / samples;
        session.queue_input(b"done\n").map_err(|_| io::Error::other("terminal did not accept the exit line"))?;
        poll_until(&mut session, Duration::ZERO, |session, progress| progress.output_closed && session.phase() != SessionPhase::Live)?;
        if session.phase() != SessionPhase::Ended(SessionEnd::ProcessExited { code: Some(7) })
            || session.queue_input(b"ignored") != Err(InputRejected::Closed)
        {
            return Err(io::Error::other("terminal exit status or input closure did not match"));
        }
        let changes = region.change();
        let allocations = changes.allocations + changes.reallocations;
        println!("input to screen: {samples} round trips, {mean:?} mean, {allocations} allocations");
        if allocations != 0 {
            return Err(io::Error::other("terminal allocated after construction"));
        }
        Ok(())
    }

    fn late_output(id: SessionId, helper: &Path) -> io::Result<()> {
        let signal_dir = tempfile::tempdir()?;
        let release = signal_dir.path().join("release");
        let spawn = Spawn::new(FALLBACK_SHELL)
            .arg("-c")
            .arg("[ \"$TERM/$COLORTERM\" = custom/marked ] || exit 1; trap '' HUP; (attempts=200; while [ ! -e \"$1\" ]; do attempts=$((attempts-1)); [ \"$attempts\" -gt 0 ] || exit 1; sleep 0.025; done; printf 'late\none\ntwo\nthree\nfour\n') & exit 9")
            .arg("late-output")
            .arg(&release)
            .env("TERM", "custom")
            .env("COLORTERM", "marked");
        let mut session = launch(id, spawn, helper)?;
        let expected = SessionPhase::Ended(SessionEnd::ProcessExited { code: Some(9) });
        poll_until(&mut session, Duration::ZERO, |session, progress| session.phase() == expected && !progress.output_closed)?;
        std::fs::write(release, b"")?;
        poll_until(&mut session, Duration::from_millis(100), |session, progress| progress.output_closed && shows(session, 2, "four"))?;
        if session.history_len() != 2 || !"late".chars().enumerate().all(|(column, c)| session.history_cell(0, column) == Some(ScreenCell::Single(c)))
        {
            return Err(io::Error::other("late output did not survive in scrollback"));
        }
        println!("late output: painted after the child exited");
        Ok(())
    }

    fn launch(id: SessionId, spawn: Spawn, helper: &Path) -> io::Result<InProcessSession> {
        let mut pending = InProcessSession::launch(id, ScreenSize { columns: 40, rows: 4 }, 16, spawn, helper)?;
        let until = Instant::now() + DEADLINE;
        while Instant::now() < until {
            if let Some(session) = pending.try_take()? {
                return Ok(session);
            }
            std::thread::yield_now();
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "terminal did not launch"))
    }

    fn close_output_before_exit(id: SessionId, helper: &Path) -> io::Result<()> {
        let signal_dir = tempfile::tempdir()?;
        let release = signal_dir.path().join("release");
        let spawn = Spawn::new(FALLBACK_SHELL)
            .arg("-c")
            .arg("exec 0<&- 1>&- 2>&-; attempts=200; while [ ! -e \"$1\" ]; do attempts=$((attempts-1)); [ \"$attempts\" -gt 0 ] || exit 1; sleep 0.025; done; exit 8")
            .arg("closed-output")
            .arg(&release);
        let mut session = launch(id, spawn, helper)?;
        poll_until(&mut session, Duration::from_millis(10), |session, progress| progress.output_closed && session.phase() == SessionPhase::Live)?;
        let start = Instant::now();
        let wait = Duration::from_millis(8);
        let progress = session.poll_for(wait)?;
        if start.elapsed() < wait || !progress.output_closed || session.phase() != SessionPhase::Live {
            return Err(io::Error::other("a live child with closed terminal output did not honor its poll wait"));
        }
        std::fs::write(release, b"")?;
        let expected = SessionPhase::Ended(SessionEnd::ProcessExited { code: Some(8) });
        poll_until(&mut session, Duration::from_millis(10), |session, progress| progress.output_closed && session.phase() == expected)?;
        println!("closed output: waited without spinning and preserved the child's exit code");
        Ok(())
    }

    fn poll_until(
        session: &mut InProcessSession,
        max_wait: Duration,
        complete: impl Fn(&InProcessSession, SessionProgress) -> bool,
    ) -> io::Result<()> {
        let until = Instant::now() + DEADLINE;
        while Instant::now() < until {
            let progress = session.poll_for(max_wait)?;
            if complete(session, progress) {
                return Ok(());
            }
            if progress.bytes_read == 0 && progress.bytes_written == 0 {
                std::thread::yield_now();
            }
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "expected terminal output or exit did not arrive"))
    }

    fn shows(session: &InProcessSession, row: usize, text: &str) -> bool {
        text.chars().enumerate().all(|(column, c)| session.cell(row, column) == Some(ScreenCell::Single(c)))
    }

    fn pty_helper() -> io::Result<PathBuf> {
        if let Some(path) = std::env::args_os().skip(1).find(|arg| arg != "--quick" && arg != "--bench") {
            return Ok(path.into());
        }
        let build = Command::new(env!("CARGO"))
            .args(["build", "--locked", "-p", "craft-pty", "--bin", "craft-pty-helper", "--message-format=json"])
            .output()?;
        if !build.status.success() {
            return Err(io::Error::other(String::from_utf8_lossy(&build.stderr).into_owned()));
        }
        build
            .stdout
            .split(|&byte| byte == b'\n')
            .filter_map(|line| serde_json::from_slice::<serde_json::Value>(line).ok())
            .find_map(|msg| {
                if msg["reason"] == "compiler-artifact" && msg["target"]["name"] == "craft-pty-helper" {
                    msg["executable"].as_str().map(PathBuf::from)
                } else {
                    None
                }
            })
            .ok_or_else(|| io::Error::other("Cargo did not report the terminal helper executable"))
    }
}
