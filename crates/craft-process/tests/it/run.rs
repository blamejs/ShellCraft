//! Running programs: exit status, stdin, caps, deadlines, cancel, kill and the process group.

use craft_process::{Command, ErrorKind};

#[test]
fn a_missing_program_is_not_found() {
    let err = Command::new("craft-process-test-no-such-program").run().unwrap_err();
    assert_eq!(err.kind(), ErrorKind::NotFound, "{err}");
}

#[cfg(windows)]
mod windows {
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::Duration;

    use craft_process::{Command, End, Stdin};

    /// A program in the system folder, so that a program of the same name earlier on `PATH` is
    /// not run instead.
    fn system(program: &str) -> PathBuf {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32").join(program)
    }

    fn cmd(script: &str) -> Command {
        Command::new(system("cmd.exe")).args(["/d", "/c", script])
    }

    /// A long-running program that writes a line now and then.
    const PING: &str = "ping -n 600 127.0.0.1";

    /// Waits until the program prints a line that reads `ready`, and says whether one came before
    /// stdout closed.
    fn wait_ready(lines: &mpsc::Receiver<String>) -> bool {
        lines.iter().any(|line| line.trim() == "ready")
    }

    fn with_lines(cmd: Command) -> (Command, mpsc::Receiver<String>) {
        let (tx, rx) = mpsc::channel();
        (
            cmd.on_stdout_line(move |line| {
                let _ = tx.send(line.to_owned());
            }),
            rx,
        )
    }

    #[test]
    fn stdin_bytes_reach_the_program_and_its_exit_code_comes_back() {
        let out = Command::new(system("sort.exe")).stdin_bytes(b"b\r\na\r\n".to_vec()).run().unwrap();
        assert!(out.success());
        assert_eq!(out.stdout.text(), "a\r\nb\r\n");
        assert_eq!(cmd("exit 3").run().unwrap().code(), Some(3));
    }

    #[test]
    fn the_wall_deadline_stops_a_program_that_never_ends() {
        let out = Command::new(system("PING.EXE")).args(["-n", "600", "127.0.0.1"]).timeout(Duration::from_millis(200)).run().unwrap();
        assert_eq!(out.end, End::TimedOut);
        assert!(out.streams_closed);
    }

    #[test]
    fn a_batch_script_with_spaces_in_its_path_still_runs_in_the_job() {
        let dir = crate::scratch("windows batch").unwrap();
        let script = dir.join("owned program.cmd");
        std::fs::write(&script, "@echo off\r\necho batch-ready\r\nexit /b 7\r\n").unwrap();
        let output = Command::new(&script).run().unwrap();
        assert_eq!(output.stdout.text(), "batch-ready\r\n");
        assert_eq!(output.code(), Some(7));
        assert!(output.streams_closed);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Runs `script` once a line arrives on its stdin. The test writes that line after `spawn` has
    /// returned and the program is in its job, so that what the script starts is in the job too.
    fn after_go(script: &str) -> (Command, mpsc::Receiver<String>) {
        with_lines(cmd(&format!("set /p go=& {script}")).stdin(Stdin::Piped).timeout(Duration::from_secs(3600)))
    }

    #[test]
    fn a_kill_stops_the_program_and_what_it_started() {
        // The background ping shares the stdout pipe; only closing the job ends it and closes it.
        let (cmd, lines) = after_go(&format!("start /b {PING} & echo ready& {PING} >nul"));
        let mut running = cmd.spawn().unwrap();
        running.take_stdin().unwrap().write_all(b"go\r\n").unwrap();
        assert!(wait_ready(&lines));
        running.kill();
        let out = running.wait().unwrap();
        assert_eq!(out.end, End::Killed);
        assert!(out.streams_closed);
    }

    #[test]
    fn a_program_that_exits_takes_its_background_processes_with_it() {
        let (cmd, lines) = after_go(&format!("start /b {PING} & echo ready"));
        let mut running = cmd.spawn().unwrap();
        running.take_stdin().unwrap().write_all(b"go\r\n").unwrap();
        let out = running.wait().unwrap();
        assert!(wait_ready(&lines));
        assert!(out.success());
        assert!(out.streams_closed);
    }
}

#[cfg(unix)]
mod unix {
    use std::sync::mpsc;
    use std::time::Duration;

    use craft_process::{CancelToken, Command, End, Stdin};

    fn sh(script: &str) -> Command {
        Command::new("/bin/sh").args(["-c", script])
    }

    /// A command whose stdout lines are sent to the returned receiver, for handshakes with the
    /// program.
    fn with_lines(cmd: Command) -> (Command, mpsc::Receiver<String>) {
        let (tx, rx) = mpsc::channel();
        (
            cmd.on_stdout_line(move |line| {
                let _ = tx.send(line.to_owned());
            }),
            rx,
        )
    }

    #[test]
    fn stdin_bytes_reach_the_program_and_its_exit_code_comes_back() {
        let out = sh("cat; exit 3").stdin_bytes(b"one\ntwo\n".to_vec()).run().unwrap();
        assert_eq!(out.stdout.head, b"one\ntwo\n");
        assert_eq!(out.code(), Some(3));
        assert!(!out.success());
    }

    #[test]
    fn output_past_the_cap_keeps_its_head_and_its_last_bytes() {
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let out = Command::new("cat").stdin_bytes(data.clone()).stdout_cap(4096).run().unwrap();
        assert!(out.success());
        assert!(out.stdout.truncated());
        assert_eq!(out.stdout.total, data.len() as u64);
        assert_eq!(out.stdout.head, data[..4096]);
        assert!(!out.stdout.tail.is_empty());
        assert!(data.ends_with(&out.stdout.tail));
    }

    #[test]
    fn the_wall_deadline_stops_a_program_that_never_ends() {
        // cat waits on a stdin that stays open until the end of the test.
        let mut running = Command::new("cat").stdin(Stdin::Piped).timeout(Duration::from_millis(100)).spawn().unwrap();
        let _stdin = running.take_stdin();
        let out = running.wait().unwrap();
        assert_eq!(out.end, End::TimedOut);
        assert!(out.streams_closed);
    }

    #[test]
    fn the_idle_deadline_stops_a_program_that_goes_quiet() {
        // cat writes nothing and waits on a stdin that stays open until the end of the test, so
        // only the idle deadline can end the run before the wall deadline of an hour.
        let mut running =
            Command::new("cat").stdin(Stdin::Piped).timeout(Duration::from_secs(3600)).idle_timeout(Duration::from_millis(200)).spawn().unwrap();
        let _stdin = running.take_stdin();
        assert_eq!(running.wait().unwrap().end, End::Idle);
    }

    #[test]
    fn a_cancel_stops_the_run() {
        let token = CancelToken::new();
        let (cmd, lines) = with_lines(sh("echo ready; exec cat").stdin(Stdin::Piped).timeout(Duration::from_secs(3600)).cancel(token.clone()));
        let mut running = cmd.spawn().unwrap();
        let _stdin = running.take_stdin();
        assert_eq!(lines.recv().unwrap(), "ready");
        token.cancel();
        assert_eq!(running.wait().unwrap().end, End::Canceled);
    }

    #[test]
    fn a_kill_stops_the_program_and_what_it_started() {
        // The background sleep holds the stdout pipe; only a kill of the whole group closes it.
        let (cmd, lines) = with_lines(sh("sleep 100000 & echo ready; wait").timeout(Duration::from_secs(3600)));
        let running = cmd.spawn().unwrap();
        assert_eq!(lines.recv().unwrap(), "ready");
        running.kill();
        let out = running.wait().unwrap();
        assert_eq!(out.end, End::Killed);
        assert!(out.streams_closed);
    }

    #[test]
    fn a_program_that_exits_takes_its_background_processes_with_it() {
        let out = sh("sleep 100000 & echo ready").timeout(Duration::from_secs(3600)).run().unwrap();
        assert!(out.success());
        assert_eq!(out.stdout.text(), "ready\n");
        assert!(out.streams_closed);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_pipe_held_outside_the_group_is_given_up_after_the_grace() {
        let dir = crate::scratch("run-stray").unwrap();
        let (go, left) = (dir.join("go"), dir.join("left"));
        assert!(Command::new("mkfifo").arg(&go).arg(&left).run().unwrap().success());
        // The stray leaves the group with setsid and holds stdout and stderr. The program exits
        // only once the stray has told it, through `left`, that it is outside the group. The
        // stray writes a line only after the test opens `go`, which is after the result.
        let script = r#"setsid sh -c 'echo > "$2"; read x < "$1"; echo late' stray "$1" "$2" & read y < "$2"; echo ready"#;
        let (cmd, lines) = with_lines(Command::new("/bin/sh").args(["-c", script, "sh"]).arg(&go).arg(&left).timeout(Duration::from_secs(3600)));
        let out = cmd.run().unwrap();
        assert!(out.success());
        assert!(!out.streams_closed);
        assert_eq!(out.stdout.text(), "ready\n");
        std::fs::write(&go, b"go\n").unwrap();
        // The line callback goes away when the stdout reader ends, once the stray has exited.
        assert_eq!(lines.iter().collect::<Vec<_>>(), ["ready"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dropping_a_running_process_stops_it() {
        let (cmd, lines) = with_lines(sh("echo ready; exec cat").stdin(Stdin::Piped).timeout(Duration::from_secs(3600)));
        let mut running = cmd.spawn().unwrap();
        let _stdin = running.take_stdin();
        assert_eq!(lines.recv().unwrap(), "ready");
        drop(running);
        // The line callback, and with it the sender, goes away when the stdout reader ends,
        // which happens only once cat is gone.
        while lines.recv().is_ok() {}
    }

    #[test]
    fn a_line_callback_gets_every_line_of_its_stream() {
        let (tx, rx) = mpsc::channel();
        let out = sh("printf 'a\\r\\nb\\n' >&2; printf 'c'")
            .on_stderr_line(move |line| {
                let _ = tx.send(line.to_owned());
            })
            .run()
            .unwrap();
        assert_eq!(rx.iter().collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(out.stderr.head, b"a\r\nb\n");
        assert_eq!(out.stdout.head, b"c");
    }
}
