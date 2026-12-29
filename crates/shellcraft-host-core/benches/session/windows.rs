use std::io::{self, Write};
use std::sync::Arc;
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use craft_queue::Wake;
use shellcraft_host_core::{WindowsCommand, WindowsSession};
use shellcraft_proto::session::{ScreenCell, ScreenSize, SessionId, SessionPhase, TerminalSession};
use stats_alloc::Region;

const SIZE: ScreenSize = ScreenSize { columns: 68, rows: 8 };
const DEADLINE: Duration = Duration::from_secs(5);
const FLOOD_CHILD: &str = "--shellcraft-flood-child";
const FLOOD_READY: &str = "flood-ready";
const FLOOD_ROW: &str = "flood-row";
const FLOOD_MAX_BLOCKS: usize = 32_768;

struct OwnerWake(Thread);

impl Wake for OwnerWake {
    fn wake(&self) {
        self.0.unpark();
    }
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args_os().any(|arg| arg == FLOOD_CHILD) {
        return Ok(produce_flood()?);
    }
    let samples: u32 = if std::env::args_os().any(|arg| arg == "--quick") { 32 } else { 256 };
    let id = "f8e3287e-9539-4091-9a78-704cc1e2f309".parse::<SessionId>()?;
    let mut command = WindowsCommand::new("cmd.exe");
    command.args(["/d", "/q"]);
    let mut session = WindowsSession::launch(id, SIZE, 16, command, Arc::new(OwnerWake(thread::current())))?.wait()?;
    send_line(&mut session, b"echo warm-session\r")?;
    wait_for(&mut session, "warm-session", || Ok(false))?;
    let draws = sample_lines(samples, "shellcraft");
    let mut unloaded = Vec::with_capacity(draws.len());
    let region = Region::new(super::GLOBAL);
    let start = Instant::now();
    for (input, expected) in &draws {
        let start = Instant::now();
        send_line(&mut session, input.as_bytes())?;
        wait_for(&mut session, expected, || Ok(false))?;
        unloaded.push(start.elapsed());
    }
    let mean = start.elapsed() / samples;
    let allocations = region.change().allocations;
    println!("Windows input to screen: {samples} round trips, {mean:?} mean, {allocations} allocations");
    print_distribution("Windows unloaded input to screen", &mut unloaded);
    loaded_round_trips(&mut session, samples)?;
    session.close_and_wait()?;
    Ok(())
}

fn sample_lines(samples: u32, prefix: &str) -> Vec<(String, String)> {
    (0..samples)
        .map(|sample| {
            let marker = format!("{prefix}-{sample:03}");
            (format!("echo {marker}\r"), marker)
        })
        .collect()
}

fn loaded_round_trips(session: &mut WindowsSession, samples: u32) -> Result<(), Box<dyn std::error::Error>> {
    let id = "4f72e293-b18c-4823-a94f-18429581ed8e".parse::<SessionId>()?;
    let mut command = WindowsCommand::new(std::env::current_exe()?);
    command.args([FLOOD_CHILD]);
    let mut flood = WindowsSession::launch(id, SIZE, 16, command, Arc::new(OwnerWake(thread::current())))?.wait()?;
    let draws = sample_lines(samples, "loaded-shellcraft");
    let mut loaded = Vec::with_capacity(draws.len());
    wait_for(&mut flood, FLOOD_READY, || Ok(false))?;
    send_line(&mut flood, b"go\r")?;
    wait_for(&mut flood, FLOOD_ROW, || Ok(false))?;
    let mut flood_bytes = 0;
    let mut samples_with_output = 0;
    for (input, expected) in &draws {
        let bytes_before = flood_bytes;
        let start = Instant::now();
        send_line(session, input.as_bytes())?;
        wait_for(session, expected, || {
            let progress = flood.poll()?;
            if flood.phase() != SessionPhase::Live || progress.output_closed {
                return Err(io::Error::other("the concurrent output fixture finished before the input samples"));
            }
            flood_bytes += progress.bytes_read;
            Ok(progress.bytes_read != 0)
        })?;
        loaded.push(start.elapsed());
        samples_with_output += usize::from(flood_bytes > bytes_before);
    }
    flood.close_and_wait()?;
    if flood_bytes == 0 {
        return Err(io::Error::other("the owner received no concurrent output during the input samples").into());
    }
    print_distribution("Windows loaded input to screen", &mut loaded);
    println!("Windows concurrent output: {flood_bytes} console bytes during {samples_with_output}/{samples} input samples");
    Ok(())
}

fn print_distribution(label: &str, durations: &mut [Duration]) {
    durations.sort_unstable();
    let p50 = durations[(durations.len() * 50).div_ceil(100) - 1];
    let p95 = durations[(durations.len() * 95).div_ceil(100) - 1];
    let max = durations[durations.len() - 1];
    println!("{label}: p50 {p50:?}, p95 {p95:?}, max {max:?}");
}

fn produce_flood() -> io::Result<()> {
    let block = format!("{FLOOD_ROW} abcdefghijklmnopqrstuvwxyz ABCDEFGHIJKLMNOPQRSTUVWXYZ\r\n").repeat(64);
    let mut output = io::stdout().lock();
    writeln!(output, "{FLOOD_READY}")?;
    output.flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    if input.trim() != "go" {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the concurrent output fixture did not receive its start command"));
    }
    for _ in 0..FLOOD_MAX_BLOCKS {
        output.write_all(block.as_bytes())?;
    }
    output.flush()
}

fn send_line(session: &mut WindowsSession, bytes: &[u8]) -> io::Result<()> {
    session.queue_input(bytes).map_err(|error| io::Error::other(format!("benchmark input rejected: {error:?}")))
}

fn wait_for(session: &mut WindowsSession, expected: &str, mut poll_peer: impl FnMut() -> io::Result<bool>) -> io::Result<()> {
    let deadline = Instant::now() + DEADLINE;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "Windows round trip timed out"));
        }
        let peer_progress = poll_peer()?;
        let progress = session.poll()?;
        let displayed = (0..usize::from(SIZE.rows))
            .any(|row| expected.chars().enumerate().all(|(column, ch)| session.cell(row, column) == Some(ScreenCell::Single(ch))));
        if displayed {
            return Ok(());
        }
        if !peer_progress && progress.bytes_read == 0 && progress.bytes_written == 0 {
            thread::park_timeout(deadline - now);
        }
    }
}
