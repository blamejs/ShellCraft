use std::sync::Arc;
use std::thread::{self, Thread};
use std::time::{Duration, Instant};
use std::{fs, io};

use craft_queue::Wake;
use shellcraft_host_core::{WindowsCommand, WindowsSession};
use shellcraft_proto::session::{InputRejected, ScreenCell, ScreenSize, SessionEnd, SessionId, SessionPhase, TerminalSession};

struct WakeTest(Thread);

impl Wake for WakeTest {
    fn wake(&self) {
        self.0.unpark();
    }
}

#[test]
fn a_live_windows_shell_paints_output_and_keeps_its_exit_status() -> Result<(), Box<dyn std::error::Error>> {
    let mut command = WindowsCommand::new("cmd.exe");
    command.args(["/d", "/q", "/c", "set /p shellcraft_line=& echo windows-host-proof& exit /b 17"]);
    let id = "8b6044c7-0bb2-41d8-a1a1-00d08050c052".parse::<SessionId>()?;
    let size = ScreenSize { columns: 68, rows: 8 };
    let wake = Arc::new(WakeTest(thread::current()));
    let launch = WindowsSession::launch(id, size, 32, command, wake)?;
    let mut session = launch.wait()?;
    assert_eq!(session.phase(), SessionPhase::Live);
    assert_eq!(session.queue_input(b"start\r"), Ok(()));
    drain_until_exit(&mut session)?;
    assert_eq!(session.phase(), SessionPhase::Ended(SessionEnd::ProcessExited { code: Some(17) }));
    assert!(
        (0..usize::from(size.rows))
            .any(|row| "windows-host-proof".chars().enumerate().all(|(column, ch)| session.cell(row, column) == Some(ScreenCell::Single(ch))))
    );
    assert!(session.changed_rows().next().is_some());
    assert_eq!(session.queue_input(b"echo after exit\r"), Err(InputRejected::Closed));
    session.close_and_wait()?;
    Ok(())
}

#[test]
fn a_quiet_windows_leader_wakes_the_host_with_an_attached_descendant() -> Result<(), Box<dyn std::error::Error>> {
    let signals = tempfile::tempdir()?;
    let descendant_started = signals.path().join("ready");
    let release_leader = signals.path().join("exit");
    let mut command = WindowsCommand::new("powershell.exe");
    command.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        r#"$ErrorActionPreference = 'Stop';
        $descendant = Start-Process -NoNewWindow -PassThru -FilePath powershell.exe -ArgumentList '-NoProfile -NonInteractive -Command Start-Sleep -Seconds 60';
        [IO.File]::WriteAllText($env:SHELLCRAFT_DESCENDANT_STARTED, [string]$descendant.Id);
        $deadline = [DateTime]::UtcNow.AddSeconds(30);
        while (-not [IO.File]::Exists($env:SHELLCRAFT_RELEASE_LEADER)) {
            if ([DateTime]::UtcNow -ge $deadline) { exit 90 }
            Start-Sleep -Milliseconds 10
        }
        exit 37"#,
    ]);
    command.env("SHELLCRAFT_DESCENDANT_STARTED", &descendant_started);
    command.env("SHELLCRAFT_RELEASE_LEADER", &release_leader);
    let id = "df6f7540-6ef7-492a-b74c-d774705d913d".parse::<SessionId>()?;
    let size = ScreenSize { columns: 68, rows: 8 };
    let wake = Arc::new(WakeTest(thread::current()));
    let mut session = WindowsSession::launch(id, size, 32, command, wake)?.wait()?;

    let startup_deadline = Instant::now() + Duration::from_secs(15);
    while !descendant_started.exists() {
        let _ = session.poll()?;
        assert_eq!(session.phase(), SessionPhase::Live);
        assert!(Instant::now() < startup_deadline, "the attached descendant did not start");
        thread::sleep(Duration::from_millis(10));
    }
    let _ = session.poll()?;
    thread::park_timeout(Duration::ZERO);
    fs::write(&release_leader, [])?;

    let exit_deadline = Instant::now() + Duration::from_secs(10);
    while session.phase() == SessionPhase::Live {
        let now = Instant::now();
        assert!(now < exit_deadline, "the quiet leader's exit did not wake the host");
        thread::park_timeout(exit_deadline - now);
        assert!(Instant::now() < exit_deadline, "the quiet leader's exit did not wake the host");
        let _ = session.poll()?;
    }
    assert_eq!(session.phase(), SessionPhase::Ended(SessionEnd::ProcessExited { code: Some(37) }));
    assert_eq!(session.queue_input(b"late input"), Err(InputRejected::Closed));
    session.close_and_wait()?;
    Ok(())
}

fn drain_until_exit(session: &mut WindowsSession) -> io::Result<()> {
    loop {
        let progress = session.poll()?;
        if progress.output_closed && matches!(session.phase(), SessionPhase::Ended(_)) {
            return Ok(());
        }
        if progress.bytes_read == 0 && progress.bytes_written == 0 {
            thread::park();
        }
    }
}
