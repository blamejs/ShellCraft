use std::io::{self, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::Arc;
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, Thread};

use craft_queue::Wake;
use shellcraft_host_core::{WindowsCommand, WindowsSession};
use shellcraft_proto::session::{InputRejected, ScreenCell, ScreenSize, SessionEnd, SessionId, SessionPhase, TerminalSession};

struct WakeTest(Thread);

impl Wake for WakeTest {
    fn wake(&self) {
        self.0.unpark();
    }
}

struct ChannelWake(SyncSender<()>);

impl Wake for ChannelWake {
    fn wake(&self) {
        let _ = self.0.try_send(());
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
    let descendant_ready = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let release_leader = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let mut command = WindowsCommand::new("powershell.exe");
    command.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        r#"$ErrorActionPreference = 'Stop';
        $descendant = '$control = [Net.Sockets.TcpClient]::new(''127.0.0.1'', [int]$env:SHELLCRAFT_DESCENDANT_PORT); $null = $control.GetStream().ReadByte()';
        $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($descendant));
        Start-Process -NoNewWindow -FilePath powershell.exe -ArgumentList "-NoProfile -NonInteractive -EncodedCommand $encoded";
        $control = [Net.Sockets.TcpClient]::new('127.0.0.1', [int]$env:SHELLCRAFT_LEADER_PORT);
        if ($control.GetStream().ReadByte() -ne 1) { exit 90 }
        exit 37"#,
    ]);
    command.env("SHELLCRAFT_DESCENDANT_PORT", descendant_ready.local_addr()?.port().to_string());
    command.env("SHELLCRAFT_LEADER_PORT", release_leader.local_addr()?.port().to_string());
    let id = "df6f7540-6ef7-492a-b74c-d774705d913d".parse::<SessionId>()?;
    let size = ScreenSize { columns: 68, rows: 8 };
    let (wake, notification) = mpsc::sync_channel(1);
    let mut session = WindowsSession::launch(id, size, 32, command, Arc::new(ChannelWake(wake)))?.wait()?;

    // The descendant stays attached and silent while its control stream remains open.
    let (descendant_control, _) = descendant_ready.accept()?;
    let (mut leader_control, _) = release_leader.accept()?;
    let _ = session.poll()?;
    assert_eq!(session.phase(), SessionPhase::Live);
    while notification.try_recv().is_ok() {}
    leader_control.write_all(&[1])?;

    while session.phase() == SessionPhase::Live {
        notification.recv()?;
        let _ = session.poll()?;
    }
    assert_eq!(session.phase(), SessionPhase::Ended(SessionEnd::ProcessExited { code: Some(37) }));
    assert_eq!(session.queue_input(b"late input"), Err(InputRejected::Closed));
    session.close_and_wait()?;
    drop(descendant_control);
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
