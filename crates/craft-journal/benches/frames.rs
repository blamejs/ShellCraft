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
    const WHEN: Timestamp = Timestamp { elapsed_nanos: 0, unix_millis: 0 };
    const SEGMENT_FRAMES: usize = 32;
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
            let passes = target_bytes.div_ceil(payload.len() * SEGMENT_FRAMES);
            let frames = passes * SEGMENT_FRAMES;
            let mut writer = Writer::new(io::sink(), STREAM, &key, FIRST)?;
            writer.append(Kind::Output, WHEN, &payload, &mut SysRng)?;

            let allocations = Region::new(GLOBAL);
            let started = Instant::now();
            for _ in 0..frames {
                writer.append(Kind::Output, WHEN, black_box(&payload), &mut SysRng)?;
            }
            let elapsed = started.elapsed();
            let counts = allocations.change();
            report(name, "append", frames * payload.len(), elapsed, counts.allocations + counts.reallocations);

            let mut writer = Writer::new(Vec::new(), STREAM, &key, FIRST)?;
            for _ in 0..SEGMENT_FRAMES {
                writer.append(Kind::Output, WHEN, &payload, &mut SysRng)?;
            }
            let segment = writer.into_inner();
            let mut verify = Reader::new(segment.as_slice(), STREAM, &key, FIRST)?;
            read_segment(&mut verify, &payload, true)?;

            let mut elapsed = Duration::ZERO;
            let mut alloc_count = 0;
            for _ in 0..passes {
                let mut reader = Reader::new(segment.as_slice(), STREAM, &key, FIRST)?;
                let allocations = Region::new(GLOBAL);
                let started = Instant::now();
                read_segment(&mut reader, &payload, false)?;
                elapsed += started.elapsed();
                let counts = allocations.change();
                alloc_count += counts.allocations + counts.reallocations;
            }
            report(name, "replay", frames * payload.len(), elapsed, alloc_count);
            println!("    {SEGMENT_FRAMES} frames per segment, {} stored bytes", segment.len());
        }
        Ok(())
    }

    fn read_segment(reader: &mut Reader<impl Read>, payload: &[u8], verify: bool) -> io::Result<()> {
        for _ in 0..SEGMENT_FRAMES {
            let frame = reader.read_next()?.ok_or(ErrorKind::UnexpectedEof)?;
            if frame.kind != Kind::Output || frame.payload.len() != payload.len() || (verify && frame.payload != payload) {
                return Err(io::Error::new(ErrorKind::InvalidData, "journal benchmark output changed"));
            }
            black_box(frame.payload);
        }
        if reader.read_next()?.is_some() {
            return Err(io::Error::new(ErrorKind::InvalidData, "journal benchmark read extra frames"));
        }
        Ok(())
    }

    fn report(name: &str, operation: &str, bytes: usize, elapsed: Duration, allocations: usize) {
        let bytes_per_second = bytes as f64 / elapsed.as_secs_f64();
        println!(
            "{name:>24} {operation:<6} {:>9.2} MB/s {:>9.2} MiB/s   {allocations} allocations",
            bytes_per_second / 1_000_000.0,
            bytes_per_second / 1_048_576.0
        );
    }
}
