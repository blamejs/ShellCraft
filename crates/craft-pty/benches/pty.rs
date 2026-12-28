//! `cargo bench -p craft-pty`: the cost of paste chunking, the input buffer and a PTY round trip.
//!
//! - `chunk_len`: cuts 16 MiB of 80-column lines into canonical pieces; prints the throughput.
//! - `input`: pushes 16 MiB through a 64 KiB `InputBuffer` in 4 KiB pieces; prints the
//!   throughput.
//! - `keystroke`: one byte written to `cat` in raw mode and read back through `PtyLoop`, many
//!   times; prints the mean round trip.
//! - `throughput`: 64 MiB written to `cat` in raw mode and read back; prints the throughput.

// A benchmark stops at the first failure, as a test does.
#![allow(clippy::unwrap_used)]

use std::hint::black_box;
use std::time::Instant;

use craft_pty::InputBuffer;
use craft_pty::paste::{CANON_CHUNK, chunk_len};

const MIB: f64 = 1024.0 * 1024.0;

fn main() {
    let mut paste = Vec::with_capacity(16 << 20);
    while paste.len() < 16 << 20 {
        paste.extend_from_slice(&[b'l'; 79]);
        paste.push(b'\n');
    }
    let start = Instant::now();
    let mut rest = paste.as_slice();
    let mut pieces = 0u64;
    while !rest.is_empty() {
        let n = chunk_len(black_box(rest), CANON_CHUNK);
        rest = &rest[n..];
        pieces += 1;
    }
    let elapsed = start.elapsed();
    println!(
        "chunk_len: {:.1} MiB in {pieces} pieces in {elapsed:?}, {:.0} MiB/s",
        paste.len() as f64 / MIB,
        paste.len() as f64 / MIB / elapsed.as_secs_f64()
    );

    let mut buf = InputBuffer::new(64 * 1024);
    let start = Instant::now();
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
    let elapsed = start.elapsed();
    println!("input: {:.1} MiB in {elapsed:?}, {:.0} MiB/s", moved as f64 / MIB, moved as f64 / MIB / elapsed.as_secs_f64());

    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"))]
    unix::run();
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"))]
mod unix {
    use std::path::Path;
    use std::time::Instant;

    use craft_pty::{FALLBACK_SHELL, Output, PtyLoop, Spawn};

    use super::MIB;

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

    pub fn run() {
        let (mut lp, mut child) = cat();
        let mut buf = [0u8; 64 * 1024];
        const KEYS: u32 = 5_000;
        let start = Instant::now();
        for _ in 0..KEYS {
            lp.input().try_push(b"k").unwrap();
            let mut got = 0;
            while got == 0 {
                if let Output::Data(n) = lp.turn(&mut buf, None).unwrap().output {
                    got += n;
                }
            }
        }
        let per_key = start.elapsed() / KEYS;
        println!("keystroke: {KEYS} round trips through `cat`, {per_key:?} per round trip");

        const BYTES: usize = 64 << 20;
        let block = vec![b't'; 64 * 1024];
        let start = Instant::now();
        let (mut sent, mut read) = (0usize, 0usize);
        while read < BYTES {
            if sent < BYTES {
                sent += lp.input().push_partial(&block[..block.len().min(BYTES - sent)]);
            }
            if let Output::Data(n) = lp.turn(&mut buf, None).unwrap().output {
                read += n;
            }
        }
        let elapsed = start.elapsed();
        println!("throughput: {:.0} MiB through `cat` in {elapsed:?}, {:.0} MiB/s", BYTES as f64 / MIB, BYTES as f64 / MIB / elapsed.as_secs_f64());
        child.kill().unwrap();
        let _ = child.wait();
    }
}
