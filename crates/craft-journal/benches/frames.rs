//! In-memory frame throughput and steady-state allocation counts for terminal output.

#[cfg(not(target_arch = "wasm32"))]
fn main() -> std::io::Result<()> {
    native::run()
}

#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::alloc::System;
    use std::hint::black_box;
    use std::io::{self, ErrorKind, Read};
    use std::num::NonZeroU64;
    use std::time::{Duration, Instant};

    use craft_journal::{Kind, MAX_PAYLOAD, Reader, Timestamp, Writer};
    use getrandom::SysRng;
    use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

    #[global_allocator]
    static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

    const STREAM: [u8; 16] = [1; 16];
    const FIRST: NonZeroU64 = NonZeroU64::MIN;
    const WHEN: Timestamp = Timestamp { elapsed_nanos: 123, unix_millis: -456 };
    const TEXT: &[u8] = "\x1b[32mcompiled\x1b[0m café \u{2192} target/debug\r\n".as_bytes();

    pub(super) fn run() -> io::Result<()> {
        let quick = std::env::args_os().any(|argument| argument == "--quick");
        let target_bytes: usize = if quick { 8 << 20 } else { 128 << 20 };
        // This seed controls the benchmark payload. The test key and frame nonces use system randomness.
        let mut state = 0x2c75_110d_392f_91aa_u64;
        let incompressible: Vec<u8> = (0..MAX_PAYLOAD)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 56) as u8
            })
            .collect();
        let mut key = [0; 32];
        getrandom::fill(&mut key).map_err(io::Error::other)?;

        let small: Vec<u8> = TEXT.iter().copied().cycle().take(4096).collect();
        let large: Vec<u8> = TEXT.iter().copied().cycle().take(MAX_PAYLOAD).collect();
        for (name, payload) in [("styled text 4 KiB", small), ("styled text 64 KiB", large), ("incompressible 64 KiB", incompressible)] {
            let frames = target_bytes.div_ceil(payload.len());
            let mut warmup = Writer::new(Vec::new(), STREAM, &key, FIRST)?;
            warmup.append(Kind::Output, WHEN, &payload, &mut SysRng)?;
            let frame_bytes = warmup.into_inner().len();
            let mut writer = Writer::new(Vec::with_capacity(frame_bytes * frames), STREAM, &key, FIRST)?;

            let allocations = Region::new(GLOBAL);
            let started = Instant::now();
            for _ in 0..frames {
                writer.append(Kind::Output, WHEN, black_box(&payload), &mut SysRng)?;
            }
            let elapsed = started.elapsed();
            let counts = allocations.change();

            let sealed = writer.into_inner();
            let mut verify = Reader::new(sealed.as_slice(), STREAM, &key, FIRST)?;
            read_frames(&mut verify, frames, &payload, true)?;
            check_end(&mut verify)?;
            report(name, "append capture", frames * payload.len(), elapsed, counts.allocations + counts.reallocations);

            let mut reader = Reader::new(sealed.as_slice(), STREAM, &key, FIRST)?;
            let allocations = Region::new(GLOBAL);
            let started = Instant::now();
            read_frames(&mut reader, frames, &payload, false)?;
            let elapsed = started.elapsed();
            let counts = allocations.change();
            check_end(&mut reader)?;
            report(name, "replay capture", frames * payload.len(), elapsed, counts.allocations + counts.reallocations);
            println!("    {frames} frames, {} stored bytes", sealed.len());
        }
        Ok(())
    }

    fn read_frames(reader: &mut Reader<impl Read>, frames: usize, payload: &[u8], verify: bool) -> io::Result<()> {
        for index in 0..frames {
            let frame = reader.read_next()?.ok_or(ErrorKind::UnexpectedEof)?;
            let mismatched_receipt =
                verify && (frame.payload != payload || frame.timestamp != WHEN || frame.sequence.get() != FIRST.get() + index as u64);
            if frame.kind != Kind::Output || frame.payload.len() != payload.len() || mismatched_receipt {
                return Err(io::Error::new(ErrorKind::InvalidData, "journal benchmark output changed"));
            }
            black_box(frame.payload);
        }
        Ok(())
    }

    fn check_end(reader: &mut Reader<impl Read>) -> io::Result<()> {
        if reader.read_next()?.is_some() {
            return Err(io::Error::new(ErrorKind::InvalidData, "journal benchmark read extra frames"));
        }
        Ok(())
    }

    fn report(name: &str, operation: &str, bytes: usize, elapsed: Duration, allocations: usize) {
        let bytes_per_second = bytes as f64 / elapsed.as_secs_f64();
        println!(
            "{name:>24} {operation:<14} {:>9.2} MB/s {:>9.2} MiB/s   {allocations} allocations",
            bytes_per_second / 1_000_000.0,
            bytes_per_second / 1_048_576.0
        );
    }
}
