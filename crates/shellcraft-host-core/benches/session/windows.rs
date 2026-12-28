use std::io;
use std::sync::Arc;
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use craft_queue::Wake;
use shellcraft_host_core::{WindowsCommand, WindowsSession};
use shellcraft_proto::session::{ScreenCell, ScreenSize, SessionId, TerminalSession};
use stats_alloc::Region;

const SIZE: ScreenSize = ScreenSize { columns: 68, rows: 8 };
const DEADLINE: Duration = Duration::from_secs(5);

struct OwnerWake(Thread);

impl Wake for OwnerWake {
    fn wake(&self) {
        self.0.unpark();
    }
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let samples = if std::env::args_os().any(|arg| arg == "--quick") { 32 } else { 256 };
    let id = "f8e3287e-9539-4091-9a78-704cc1e2f309".parse::<SessionId>()?;
    let mut command = WindowsCommand::new("cmd.exe");
    command.args(["/d", "/q"]);
    let mut session = WindowsSession::launch(id, SIZE, 16, command, Arc::new(OwnerWake(thread::current())))?.wait()?;
    round_trip(&mut session, b"echo warm-session\r", "warm-session")?;
    let draws: Vec<_> = (0..samples).map(|sample| (format!("echo shellcraft-{sample:03}\r"), format!("shellcraft-{sample:03}"))).collect();
    let region = Region::new(super::GLOBAL);
    let start = Instant::now();
    for (input, expected) in &draws {
        round_trip(&mut session, input.as_bytes(), expected)?;
    }
    let mean = start.elapsed() / samples;
    let allocations = region.change().allocations;
    println!("Windows input to screen: {samples} round trips, {mean:?} mean, {allocations} allocations");
    session.close_and_wait()?;
    Ok(())
}

fn round_trip(session: &mut WindowsSession, bytes: &[u8], expected: &str) -> io::Result<()> {
    session.queue_input(bytes).map_err(|error| io::Error::other(format!("benchmark input rejected: {error:?}")))?;
    let deadline = Instant::now() + DEADLINE;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "Windows round trip timed out"));
        }
        let progress = session.poll()?;
        let displayed = (0..usize::from(SIZE.rows))
            .any(|row| expected.chars().enumerate().all(|(column, ch)| session.cell(row, column) == Some(ScreenCell::Single(ch))));
        if displayed {
            return Ok(());
        }
        if progress.bytes_read == 0 && progress.bytes_written == 0 {
            thread::park_timeout(deadline - now);
        }
    }
}
