//! Running programs: exit status, stdin, caps, deadlines, cancel, kill and the process group.

use craft_process::{Command, ErrorKind};

#[test]
fn a_missing_program_is_not_found() {
    let err = Command::new("craft-process-test-no-such-program").run().unwrap_err();
    assert_eq!(err.kind(), ErrorKind::NotFound, "{err}");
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
        let mut running = sh("echo ready; exec cat")
            .stdin(Stdin::Piped)
            .timeout(Duration::from_secs(3600))
            .idle_timeout(Duration::from_millis(200))
            .spawn()
            .unwrap();
        let _stdin = running.take_stdin();
        let out = running.wait().unwrap();
        assert_eq!(out.end, End::Idle);
        assert_eq!(out.stdout.text(), "ready\n");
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
