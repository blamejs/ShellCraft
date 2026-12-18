//! `cargo bench -p craft-process`: the cost of one run and the capture throughput.
//!
//! - `run`: start `true`, supervise it and collect its result, many times; prints the mean time
//!   per run.
//! - `capture`: `cat` copies 64 MiB from stdin to stdout, captured with a 1 MiB cap; prints the
//!   throughput.

#[cfg(unix)]
fn main() {
    use std::time::Instant;

    use craft_process::Command;

    const RUNS: u32 = 200;
    let start = Instant::now();
    for _ in 0..RUNS {
        let out = Command::new("true").run();
        assert!(out.is_ok_and(|o| o.success()), "`true` did not run");
    }
    let per_run = start.elapsed() / RUNS;
    println!("run: {RUNS} runs of `true`, {per_run:?} per run");

    const BYTES: usize = 64 * 1024 * 1024;
    let data = vec![b'x'; BYTES];
    let start = Instant::now();
    let out = Command::new("cat").stdin_bytes(data).stdout_cap(1024 * 1024).run();
    let elapsed = start.elapsed();
    assert!(out.is_ok_and(|o| o.success() && o.stdout.total == BYTES as u64), "`cat` did not copy its input");
    let mib_per_s = (BYTES as f64 / (1024.0 * 1024.0)) / elapsed.as_secs_f64();
    println!("capture: 64 MiB through `cat` in {elapsed:?}, {mib_per_s:.0} MiB/s");
}

#[cfg(not(unix))]
fn main() {
    println!("the benchmarks use `true` and `cat`, and run on Unix only");
}
