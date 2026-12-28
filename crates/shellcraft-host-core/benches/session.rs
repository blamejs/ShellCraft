//! A native input and screen round trip through a packaged PTY helper.

#[cfg(unix)]
#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &stats_alloc::INSTRUMENTED_SYSTEM;

#[cfg(unix)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::io;
    use std::time::{Duration, Instant};

    use craft_pty::{FALLBACK_SHELL, Spawn};
    use shellcraft_host_core::InProcessSession;
    use shellcraft_proto::session::{InputRejected, ScreenCell, ScreenSize, SessionEnd, SessionId, SessionPhase, TerminalSession};
    use stats_alloc::Region;

    let helper = pty_helper()?;
    let id = "40fd6499-7058-4776-99fe-bc11ec342166".parse::<SessionId>()?;
    let size = ScreenSize { columns: 40, rows: 4 };
    let spawn = Spawn::new(FALLBACK_SHELL).arg("-c").arg("stty -echo; printf 'ready\\n'; IFS= read -r line; printf 'input:%s\\n' \"$line\"; exit 7");
    let mut session = InProcessSession::launch(id, size, 16, spawn, &helper)?;
    let oversized = [b'x'; (64 * 1024) + 1];
    if session.queue_input(&oversized) != Err(InputRejected::TooLarge { limit: 64 * 1024 }) {
        return Err(io::Error::other("an oversized input event was not rejected separately").into());
    }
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
    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "terminal did not end after the reply").into());
        }
        let progress = session.poll()?;
        written += progress.bytes_written;
        read += progress.bytes_read;
        if progress.output_closed && session.phase() != SessionPhase::Live {
            break;
        }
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
    if allocations != 0 {
        return Err(io::Error::other("terminal allocated after construction").into());
    }

    let spawn = Spawn::new(FALLBACK_SHELL).arg("-c").arg("trap '' HUP; sleep 2 & printf 'left\\n'; exit 9");
    let mut session = InProcessSession::launch(id, size, 16, spawn, &helper)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut exited_before_closure = false;
    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "terminal background child did not close its output").into());
        }
        let progress = session.poll()?;
        if session.phase() == SessionPhase::Ended(SessionEnd::ProcessExited { code: Some(9) }) {
            exited_before_closure |= !progress.output_closed;
            if progress.output_closed {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    if !exited_before_closure || session.cell(0, 0) != Some(ScreenCell::Single('l')) {
        return Err(io::Error::other("the shell exit and terminal output did not complete independently").into());
    }
    Ok(())
}

#[cfg(not(unix))]
fn main() {}

#[cfg(unix)]
fn pty_helper() -> std::io::Result<std::path::PathBuf> {
    use std::io;
    use std::path::PathBuf;
    use std::process::Command;

    if let Some(path) = std::env::args_os().skip(1).find(|arg| arg != "--quick" && arg != "--bench") {
        return Ok(path.into());
    }
    let build =
        Command::new(env!("CARGO")).args(["build", "--locked", "-p", "craft-pty", "--bin", "craft-pty-helper", "--message-format=json"]).output()?;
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
