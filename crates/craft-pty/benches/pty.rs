//! `cargo bench -p craft-pty`: the cost of paste chunking, the input buffer and a PTY round trip.
//! Pass `--quick` after `--` for shorter workloads. Each workload checks for allocations after setup.
//!
//! - `chunk_len`: cuts 16 MiB of 80-column lines into canonical pieces; prints the throughput.
//! - `input`: pushes 16 MiB through a 64 KiB `InputBuffer` in 4 KiB pieces; prints the
//!   throughput.
//! - `keystroke`: one byte written to `cat` in raw mode and read back through `PtyLoop`, many
//!   times; prints the mean round trip.
//! - `throughput`: 64 MiB written to `cat` in raw mode and read back; prints the throughput.

// A benchmark stops at the first failure, as a test does.
#![allow(clippy::unwrap_used)]

use std::alloc::System;
use std::hint::black_box;
use std::time::{Duration, Instant};

use craft_pty::InputBuffer;
use craft_pty::paste::{CANON_CHUNK, chunk_len};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;
const MIB: f64 = 1024.0 * 1024.0;

fn measure<R>(name: &str, workload: impl FnOnce() -> R) -> (R, Duration) {
    let region = Region::new(GLOBAL);
    let start = Instant::now();
    let result = workload();
    let elapsed = start.elapsed();
    let stats = region.change();
    assert_eq!(stats.allocations + stats.reallocations, 0, "{name} allocated during the measured workload");
    (result, elapsed)
}

fn main() {
    let quick = std::env::args_os().skip(1).any(|arg| arg == "--quick");
    let paste_bytes = if quick { 1 << 20 } else { 16 << 20 };
    let mut paste = Vec::with_capacity(paste_bytes);
    while paste.len() < paste_bytes {
        paste.extend_from_slice(&[b'l'; 79]);
        paste.push(b'\n');
    }
    let (pieces, elapsed) = measure("chunk_len", || {
        let mut rest = paste.as_slice();
        let mut pieces = 0u64;
        while !rest.is_empty() {
            let n = chunk_len(black_box(rest), CANON_CHUNK);
            rest = &rest[n..];
            pieces += 1;
        }
        pieces
    });
    println!(
        "chunk_len: {:.1} MiB in {pieces} pieces in {elapsed:?}, {:.0} MiB/s",
        paste.len() as f64 / MIB,
        paste.len() as f64 / MIB / elapsed.as_secs_f64()
    );

    let mut buf = InputBuffer::new(64 * 1024);
    let (moved, elapsed) = measure("input", || {
        let mut moved = 0usize;
        for piece in paste.chunks(4096) {
            let mut piece = piece;
            while !piece.is_empty() {
                let n = buf.push_partial(piece);
                piece = &piece[n..];
                let front = buf.front().len();
                black_box(buf.front());
                buf.consume(front);
                moved += n;
            }
        }
        moved
    });
    println!("input: {:.1} MiB in {elapsed:?}, {:.0} MiB/s", moved as f64 / MIB, moved as f64 / MIB / elapsed.as_secs_f64());

    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"))]
    unix::run(quick);
    #[cfg(windows)]
    windows::run(quick).unwrap();
}

#[cfg(windows)]
mod windows {
    use std::io::{self, Read, Write};
    use std::path::PathBuf;
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
    use std::time::{Duration, Instant};

    use craft_pty::PtySize;
    use craft_pty::windows::{CommandBuilder, ConPty, Pipes};

    pub fn run(quick: bool) -> io::Result<()> {
        let keys = if quick { 250 } else { 5_000 };
        let shell = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let mut command = CommandBuilder::new(shell);
        let script = format!(
            "[Console]::WriteLine('READY>'); for ($i=0; $i -lt {keys}; $i++) {{ [void][Console]::ReadLine(); [Console]::WriteLine('ACK>') }}"
        );
        command.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
        let (mut terminal, Pipes { mut output, mut input }) = ConPty::spawn(command, PtySize::default())?;
        let (send, receive) = mpsc::channel();
        let reader = std::thread::spawn(move || -> io::Result<()> {
            let mut buffer = [0; 4096];
            loop {
                let count = output.read(&mut buffer)?;
                if count == 0 {
                    return Ok(());
                }
                if send.send(buffer[..count].to_vec()).is_err() {
                    io::copy(&mut output, &mut io::sink())?;
                    return Ok(());
                }
            }
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        let measured = (|| -> io::Result<Duration> {
            let mut captured = Vec::with_capacity(4096);
            wait_for(&receive, &mut captured, b"READY>", deadline)?;
            let start = Instant::now();
            for _ in 0..keys {
                input.write_all(b"k\r")?;
                wait_for(&receive, &mut captured, b"ACK>", deadline)?;
            }
            Ok(start.elapsed())
        })();
        let elapsed = match measured {
            Ok(elapsed) => elapsed,
            Err(error) => {
                let _ = terminal.kill();
                return Err(error);
            }
        };
        let status = loop {
            if let Some(status) = terminal.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = terminal.kill();
                return Err(io::Error::new(io::ErrorKind::TimedOut, "the benchmark child did not exit"));
            }
            std::thread::park_timeout(Duration::from_millis(1));
        };
        drop(input);
        drop(terminal);
        reader.join().unwrap()?;
        assert!(status.success());
        println!("conpty: {keys} input round trips, {:?} per round trip", elapsed / keys);
        Ok(())
    }

    fn wait_for(output: &Receiver<Vec<u8>>, captured: &mut Vec<u8>, marker: &[u8], deadline: Instant) -> io::Result<()> {
        captured.clear();
        while !captured.windows(marker.len()).any(|bytes| bytes == marker) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let bytes = output.recv_timeout(remaining).map_err(|error| match error {
                RecvTimeoutError::Timeout => io::Error::new(io::ErrorKind::TimedOut, "the pseudoconsole did not send its expected reply"),
                RecvTimeoutError::Disconnected => io::Error::new(io::ErrorKind::UnexpectedEof, "the pseudoconsole closed before its expected reply"),
            })?;
            captured.extend_from_slice(&bytes);
            if captured.len() > 64 * 1024 {
                return Err(io::Error::other("the pseudoconsole produced too much output before its expected reply"));
            }
        }
        Ok(())
    }
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"))]
mod unix {
    use std::path::Path;

    use craft_pty::{FALLBACK_SHELL, Output, PtyLoop, Spawn};

    use super::{MIB, measure};

    fn cat() -> (PtyLoop, craft_pty::Child) {
        let helper = Path::new(env!("CARGO_BIN_EXE_craft-pty-helper"));
        let (pty, child) = Spawn::new(FALLBACK_SHELL).arg("-c").arg("stty raw -echo; echo ready; exec cat").spawn(helper).unwrap();
        let mut lp = PtyLoop::new(pty, 1 << 20).unwrap();
        let mut buf = [0u8; 64];
        let mut seen = Vec::new();
        while !seen.windows(5).any(|w| w == b"ready") {
            if let Output::Data(n) = lp.turn(&mut buf, None).unwrap().output {
                seen.extend_from_slice(&buf[..n]);
            }
        }
        // `echo` ends its line with CR LF in cooked mode; wait for the LF.
        while seen.last() != Some(&b'\n') {
            if let Output::Data(n) = lp.turn(&mut buf, None).unwrap().output {
                seen.extend_from_slice(&buf[..n]);
            }
        }
        (lp, child)
    }

    pub fn run(quick: bool) {
        let (mut lp, mut child) = cat();
        let mut buf = [0u8; 64 * 1024];
        let keys = if quick { 250 } else { 5_000 };
        let ((), elapsed) = measure("keystroke", || {
            for _ in 0..keys {
                lp.input().try_push(b"k").unwrap();
                let mut got = 0;
                while got == 0 {
                    if let Output::Data(n) = lp.turn(&mut buf, None).unwrap().output {
                        got += n;
                    }
                }
            }
        });
        let per_key = elapsed / keys;
        println!("keystroke: {keys} round trips through `cat`, {per_key:?} per round trip");

        let bytes = if quick { 4 << 20 } else { 64 << 20 };
        let block = vec![b't'; 64 * 1024];
        let ((), elapsed) = measure("throughput", || {
            let (mut sent, mut read) = (0usize, 0usize);
            while read < bytes {
                if sent < bytes {
                    sent += lp.input().push_partial(&block[..block.len().min(bytes - sent)]);
                }
                if let Output::Data(n) = lp.turn(&mut buf, None).unwrap().output {
                    read += n;
                }
            }
        });
        println!("throughput: {:.0} MiB through `cat` in {elapsed:?}, {:.0} MiB/s", bytes as f64 / MIB, bytes as f64 / MIB / elapsed.as_secs_f64());
        child.kill().unwrap();
        let _ = child.wait();
    }
}
