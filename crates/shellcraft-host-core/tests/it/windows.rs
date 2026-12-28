use std::io;
use std::sync::Arc;
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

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
    command.args(["/d", "/q"]);
    let id = "8b6044c7-0bb2-41d8-a1a1-00d08050c052".parse::<SessionId>()?;
    let size = ScreenSize { columns: 68, rows: 8 };
    let wake = Arc::new(WakeTest(thread::current()));
    let launch = WindowsSession::launch(id, size, 32, command, wake)?;
    let mut session = launch.wait()?;
    assert_eq!(session.phase(), SessionPhase::Live);
    assert_eq!(session.queue_input(b"echo windows-host-proof\r"), Ok(()));
    wait_for(&mut session, |session| {
        (0..usize::from(size.rows))
            .any(|row| "windows-host-proof".chars().enumerate().all(|(column, ch)| session.cell(row, column) == Some(ScreenCell::Single(ch))))
    })?;
    assert!(session.changed_rows().next().is_some());
    assert_eq!(session.queue_input(b"exit 17\r"), Ok(()));
    wait_for(&mut session, |session| session.phase() == SessionPhase::Ended(SessionEnd::ProcessExited { code: Some(17) }))?;
    assert_eq!(session.queue_input(b"echo after exit\r"), Err(InputRejected::Closed));
    session.close_and_wait()?;
    Ok(())
}

fn wait_for(session: &mut WindowsSession, condition: impl Fn(&WindowsSession) -> bool) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "expected Windows terminal activity did not arrive"));
        }
        let progress = session.poll()?;
        if condition(session) {
            return Ok(());
        }
        if progress.bytes_read == 0 && progress.bytes_written == 0 {
            thread::park_timeout(deadline - now);
        }
    }
}
