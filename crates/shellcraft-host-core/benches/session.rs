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
    const FINAL_MARKER_MODE: &str = if cfg!(target_os = "macos") { "confirm" } else { "finish" };
    #[cfg(target_os = "macos")]
    const CLOSE_OUTPUT_CHILD: &str = "--close-output-child";
    #[cfg(target_os = "macos")]
    const WAIT_FOR_RELEASE: &str = "--wait-for-release";
    #[cfg(target_os = "macos")]
    const LEADER_CONFIRMED: &str = "leader-confirmed";

    pub fn run() -> Result<(), Box<dyn std::error::Error>> {
        #[cfg(target_os = "macos")]
        run_closed_output_child()?;
        let samples = if std::env::args_os().any(|arg| arg == "--quick") { 32 } else { 256 };
        let helper = pty_helper()?;
        let id = "40fd6499-7058-4776-99fe-bc11ec342166".parse::<SessionId>()?;
        round_trips(id, &helper, samples)?;
        #[cfg(not(target_os = "macos"))]
        late_output(id, &helper)?;
        #[cfg(target_os = "macos")]
        final_output_before_exit(id, &helper)?;
        close_output_before_exit(id, &helper)?;
        terminal_query_round_trip(id, &helper)?;
        query_flood_does_not_stop_output(id, &helper)?;
        canonical_input_keeps_its_line(id, &helper)?;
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

    #[cfg(not(target_os = "macos"))]
    fn late_output(id: SessionId, helper: &Path) -> io::Result<()> {
        let signal_dir = tempfile::tempdir()?;
        let release = signal_dir.path().join("release");
        let spawn = Spawn::new(FALLBACK_SHELL)
            .arg("-c")
            .arg(
                r#"
                [ "$TERM/$COLORTERM" = custom/marked ] || exit 1
                stty raw -echo
                trap '' HUP
                (
                    attempts=200
                    while [ ! -e "$1" ]; do
                        attempts=$((attempts-1))
                        [ "$attempts" -gt 0 ] || exit 1
                        sleep 0.025
                    done
                    printf '\033[5n'

                    printf 'late\r\none\r\ntwo\r\nthree\r\nfour\r\n'
                ) & exit 9
            "#,
            )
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
        println!("late output: painted output from a descendant after the shell exited");
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn final_output_before_exit(id: SessionId, helper: &Path) -> io::Result<()> {
        // macOS revokes the controlling terminal when its session leader exits.
        // Keep the shell alive until the host has observed its final output.
        let script = r#"
            [ "$TERM/$COLORTERM" = custom/marked ] || exit 1
            stty raw -echo
            printf 'final output'
            [ "$(dd bs=1 count=1 2>/dev/null)" = g ] || exit 2
            exit 9
        "#;
        let spawn = Spawn::new(FALLBACK_SHELL).arg("-c").arg(script).env("TERM", "custom").env("COLORTERM", "marked");
        let mut session = launch(id, spawn, helper)?;
        poll_until(&mut session, Duration::from_millis(10), |session, progress| {
            session.phase() == SessionPhase::Live && !progress.output_closed && shows(session, 0, "final output")
        })?;
        session.queue_input(b"g").map_err(|_| io::Error::other("terminal did not accept the exit acknowledgment"))?;
        poll_until(&mut session, Duration::from_millis(10), |session, progress| progress.output_closed && session.phase() != SessionPhase::Live)?;
        if session.phase() != SessionPhase::Ended(SessionEnd::ProcessExited { code: Some(9) }) || !shows(&session, 0, "final output") {
            return Err(io::Error::other("terminal final output or exit status did not match"));
        }
        println!("final output: painted the last marker before leader exit and observed terminal closure");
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

    #[cfg(target_os = "macos")]
    fn run_closed_output_child() -> io::Result<()> {
        use std::ffi::OsStr;
        use std::os::unix::process::CommandExt;
        use std::process::Stdio;

        let mut args = std::env::args_os().skip(1);
        let Some(mode) = args.next() else { return Ok(()) };
        if mode != CLOSE_OUTPUT_CHILD && mode != WAIT_FOR_RELEASE {
            return Ok(());
        }
        let release = PathBuf::from(args.next().ok_or_else(|| io::Error::other("missing terminal fixture release path"))?);
        let leader = std::process::id().to_string();
        if mode == CLOSE_OUTPUT_CHILD {
            // A shell may keep a terminal descriptor after redirecting stdio.
            // Exec the benchmark itself with null stdio and keep the same session leader.
            return Err(Command::new(std::env::current_exe()?)
                .arg(WAIT_FOR_RELEASE)
                .arg(&release)
                .arg(leader)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .exec());
        }
        if args.next().as_deref() != Some(OsStr::new(&leader)) {
            return Err(io::Error::other("closing terminal output changed the session leader"));
        }
        std::fs::write(release.with_file_name(LEADER_CONFIRMED), [])?;
        let until = Instant::now() + DEADLINE;
        while Instant::now() < until {
            if release.is_file() {
                std::process::exit(8);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "terminal fixture never received its release"))
    }

    fn close_output_before_exit(id: SessionId, helper: &Path) -> io::Result<()> {
        let signal_dir = tempfile::tempdir()?;
        let release = signal_dir.path().join("release");
        #[cfg(target_os = "macos")]
        let spawn = Spawn::new(std::env::current_exe()?).arg(CLOSE_OUTPUT_CHILD).arg(&release);
        #[cfg(not(target_os = "macos"))]
        let spawn = Spawn::new(FALLBACK_SHELL)
            .arg("-c")
            .arg("exec 0<&- 1>&- 2>&-; attempts=200; while [ ! -e \"$1\" ]; do attempts=$((attempts-1)); [ \"$attempts\" -gt 0 ] || exit 1; sleep 0.025; done; exit 8")
            .arg("closed-output")
            .arg(&release);
        let mut session = launch(id, spawn, helper)?;
        #[cfg(target_os = "macos")]
        let confirmed = release.with_file_name(LEADER_CONFIRMED);
        poll_until(&mut session, Duration::from_millis(10), |session, progress| {
            #[cfg(target_os = "macos")]
            if !confirmed.is_file() {
                return false;
            }
            progress.output_closed && session.phase() == SessionPhase::Live
        })?;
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

    fn terminal_query_round_trip(id: SessionId, helper: &Path) -> io::Result<()> {
        let script = r#"
            stty raw -echo
            printf 'ready\r\n'
            [ "$(dd bs=1 count=1 2>/dev/null)" = g ] || exit 1
            printf 'abc\033[c\033[5n\033[6n\033[?6n\033]11;?\033\\\033]11;?\007'
            expected=$(printf '\033[0n\033[2;4R\033[?2;4R\033]11;rgb:1212/3434/5656\033\\\033]11;rgb:1212/3434/5656\007')
            actual=$(dd bs=1 count="${#expected}" 2>/dev/null)
            [ "$actual" = "$expected" ] || exit 2
            stty min 0 time 1
            [ -z "$(dd bs=1 count=1 2>/dev/null)" ] || exit 3
            if [ "$1" = confirm ]; then
                stty min 1 time 0 || exit 4
            fi
            printf '\rqueries ok\r\n'
            if [ "$1" = confirm ]; then
                IFS= read -r line && [ "$line" = a ] || exit 4
            fi
        "#;
        let spawn = Spawn::new(FALLBACK_SHELL).arg("-c").arg(script).arg("queries").arg(FINAL_MARKER_MODE);
        let mut session = launch(id, spawn, helper)?;
        poll_until(&mut session, Duration::from_millis(10), |session, _| shows(session, 0, "ready"))?;
        session.set_background_color([0x12, 0x34, 0x56]);
        session.queue_input(b"g").map_err(|_| io::Error::other("terminal did not accept the query test trigger"))?;
        if cfg!(target_os = "macos") {
            acknowledge_marker(&mut session, 1, "queries ok")?;
        }
        poll_until(&mut session, Duration::from_millis(10), |session, progress| progress.output_closed && session.phase() != SessionPhase::Live)?;
        if session.phase() != SessionPhase::Ended(SessionEnd::ProcessExited { code: Some(0) }) || !shows(&session, 1, "queries ok") {
            return Err(io::Error::other("terminal queries did not return exactly one ordered reply each"));
        }
        println!("terminal queries: status, cursor and configured background matched; device identity omitted");
        Ok(())
    }

    fn query_flood_does_not_stop_output(id: SessionId, helper: &Path) -> io::Result<()> {
        let script = r#"
            stty raw -echo
            awk 'BEGIN { for (i = 0; i < 30000; i++) printf "\033[5n" }'
            printf 'flood survived\r\n'
            IFS= read -r line || exit 1
            case "$line" in *g) ;; *) exit 1 ;; esac
            printf 'keyboard works\r\n'
            if [ "$1" = confirm ]; then
                IFS= read -r line || exit 2
                case "$line" in *a) ;; *) exit 2 ;; esac
            fi
        "#;
        let spawn = Spawn::new(FALLBACK_SHELL).arg("-c").arg(script).arg("query-flood").arg(FINAL_MARKER_MODE);
        let mut session = launch(id, spawn, helper)?;
        poll_until(&mut session, Duration::from_millis(10), |session, _| shows(session, 0, "flood survived"))?;
        if session.dropped_query_replies() == 0 {
            return Err(io::Error::other("terminal query flood did not reach the reply queue limit"));
        }
        session.queue_input(b"g\n").map_err(|_| io::Error::other("a full reply queue refused keyboard input"))?;
        if cfg!(target_os = "macos") {
            acknowledge_marker(&mut session, 1, "keyboard works")?;
            poll_until(&mut session, Duration::from_millis(10), |session, progress| progress.output_closed && session.phase() != SessionPhase::Live)?;
            if session.phase() != SessionPhase::Ended(SessionEnd::ProcessExited { code: Some(0) }) {
                return Err(io::Error::other("the terminal query flood acknowledgment did not reach the shell"));
            }
        } else {
            poll_until(&mut session, Duration::from_millis(10), |session, _| shows(session, 1, "keyboard works"))?;
        }
        println!("terminal query flood: ordinary output and keyboard input kept working with a full reply queue");
        Ok(())
    }

    fn acknowledge_marker(session: &mut InProcessSession, row: usize, marker: &str) -> io::Result<()> {
        poll_until(session, Duration::from_millis(10), |session, progress| {
            session.phase() == SessionPhase::Live && !progress.output_closed && shows(session, row, marker)
        })?;
        session.queue_input(b"a\n").map_err(|_| io::Error::other("terminal did not accept the marker acknowledgment"))
    }

    fn canonical_input_keeps_its_line(id: SessionId, helper: &Path) -> io::Result<()> {
        let script = r#"
            stty icanon echo
            printf '\033[5nready\n'
            IFS= read -r line
            [ "$line" = hello ] || exit 8
            printf 'canonical input matched\n'
        "#;
        let spawn = Spawn::new(FALLBACK_SHELL).arg("-c").arg(script);
        let mut session = launch(id, spawn, helper)?;
        poll_until(&mut session, Duration::from_millis(10), |session, _| shows(session, 0, "ready"))?;
        // A turn with no keystrokes pending would otherwise send the reply into the next line.
        session.poll()?;
        session.queue_input(b"hello\n").map_err(|_| io::Error::other("terminal did not accept a canonical input line"))?;
        poll_until(&mut session, Duration::from_millis(10), |session, progress| progress.output_closed && session.phase() != SessionPhase::Live)?;
        if session.phase() != SessionPhase::Ended(SessionEnd::ProcessExited { code: Some(0) }) {
            return Err(io::Error::other("a terminal reply corrupted the user's canonical input line"));
        }
        println!("canonical input: a terminal query left the next typed line intact");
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
