//! A native input and screen round trip through a packaged PTY helper.

#[cfg(unix)]
#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &stats_alloc::INSTRUMENTED_SYSTEM;

#[cfg(unix)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::io;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use craft_pty::{FALLBACK_SHELL, Spawn};
    use shellcraft_host_core::InProcessSession;
    use shellcraft_proto::session::{InputRejected, ScreenCell, ScreenSize, SessionEnd, SessionId, SessionPhase, TerminalSession};
    use stats_alloc::Region;

    let helper = std::env::args_os()
        .skip(1)
        .find(|arg| arg != "--quick" && arg != "--bench")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "pass the absolute path to craft-pty-helper"))?;
    let id = "40fd6499-7058-4776-99fe-bc11ec342166".parse::<SessionId>()?;
    let size = ScreenSize { columns: 40, rows: 4 };
    let spawn = Spawn::new(FALLBACK_SHELL).arg("-c").arg("stty -echo; printf 'ready\\n'; IFS= read -r line; printf 'input:%s\\n' \"$line\"; exit 7");
    let mut session = InProcessSession::launch(id, size, 16, spawn, &helper)?;
    let region = Region::new(GLOBAL);
    let deadline = Instant::now() + Duration::from_secs(5);
    while session.cell(0, 4) != Some(ScreenCell::Single('y')) {
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "terminal did not print the ready marker").into());
        }
        if session.poll()?.bytes_read == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    session.clear_row_damage();
    let start = Instant::now();
    if session.queue_input(b"hello\n").is_err() {
        return Err(io::Error::other("terminal did not accept a short input line").into());
    }
    let mut written = 0;
    let mut read = 0;
    let deadline = start + Duration::from_secs(5);
    while session.phase() == SessionPhase::Live {
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "terminal did not end after the reply").into());
        }
        let progress = session.poll()?;
        written += progress.bytes_written;
        read += progress.bytes_read;
        if progress.bytes_read == 0 && progress.bytes_written == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let elapsed = start.elapsed();
    let changes = region.change();
    if session.phase() != SessionPhase::Ended(SessionEnd::ProcessExited { code: Some(7) })
        || session.queue_input(b"ignored") != Err(InputRejected::Closed)
        || written != 6
        || !session.changed_rows().eq([1])
        || !"input:hello".chars().enumerate().all(|(column, c)| session.cell(1, column) == Some(ScreenCell::Single(c)))
    {
        return Err(io::Error::other("terminal reply, exit, input or damage did not match").into());
    }
    let allocations = changes.allocations + changes.reallocations;
    println!("one session: {written} input bytes, {read} reply bytes, {:?}, {allocations} allocations", elapsed);
    if allocations == 0 { Ok(()) } else { Err(io::Error::other("terminal allocated after construction").into()) }
}

#[cfg(not(unix))]
fn main() {}
