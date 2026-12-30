//! `cargo bench -p craft-process`: the cost of one run and the capture throughput.
//!
//! - `run`: start `true`, supervise it and collect its result, many times; prints the mean time
//!   per run.
//! - `capture`: `cat` copies 64 MiB from stdin to stdout, captured with a 1 MiB cap; prints the
//!   throughput.
//! - On Windows, "windows-spawn" and "windows-run" record native process startup and completion.
//!   "windows-capture" verifies output after the child is ready.
//!
//! Pass `--quick` for 20 runs and 8 MiB on either platform.

#[cfg(unix)]
fn main() {
    use std::time::Instant;

    use craft_process::Command;

    let quick = std::env::args_os().any(|arg| arg == "--quick");
    let (runs, mib) = if quick { (20, 8) } else { (200, 64) };
    let start = Instant::now();
    for _ in 0..runs {
        let out = Command::new("true").run();
        assert!(out.is_ok_and(|o| o.success()), "`true` did not run");
    }
    let per_run = start.elapsed() / runs;
    println!("run: {runs} runs of `true`, {per_run:?} per run");

    let bytes = mib * 1024 * 1024;
    let data = vec![b'x'; bytes];
    let start = Instant::now();
    let out = Command::new("cat").stdin_bytes(data).stdout_cap(1024 * 1024).run();
    let elapsed = start.elapsed();
    assert!(out.is_ok_and(|o| o.success() && o.stdout.total == bytes as u64), "`cat` did not copy its input");
    let mib_per_s = mib as f64 / elapsed.as_secs_f64();
    println!("capture: {mib} MiB through `cat` in {elapsed:?}, {mib_per_s:.0} MiB/s");
}

#[cfg(windows)]
fn main() {
    if let Err(error) = windows::run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod windows {
    use std::error::Error;
    use std::ffi::OsStr;
    use std::io::{self, Write};
    use std::path::Path;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use craft_process::{Command, Stdin};

    const CHILD: &str = "--windows-process-bench-child";
    const READY: &str = "capture ready";
    const TIMEOUT: Duration = Duration::from_secs(30);
    const MIB: usize = 1024 * 1024;

    pub(super) fn run() -> Result<(), Box<dyn Error>> {
        let mut args = std::env::args_os().skip(1);
        let first = args.next();
        if first.as_deref() == Some(OsStr::new(CHILD)) {
            return match args.next().as_deref() {
                Some(mode) if mode == "run" => Ok(()),
                Some(mode) if mode == "capture" => child_capture().map_err(Into::into),
                _ => Err(io::Error::new(io::ErrorKind::InvalidInput, "unknown process benchmark child mode").into()),
            };
        }
        let quick = first.into_iter().chain(args).any(|arg| arg == "--quick");
        let program = std::env::current_exe()?;
        startup(&program, if quick { 20 } else { 200 })?;
        capture(&program, if quick { 8 * MIB } else { 64 * MIB })?;
        Ok(())
    }

    fn startup(program: &Path, runs: u32) -> Result<(), Box<dyn Error>> {
        let mut launched = Duration::ZERO;
        let mut completed = Duration::ZERO;
        for _ in 0..runs {
            let command = Command::new(program).args([CHILD, "run"]).timeout(TIMEOUT);
            let start = Instant::now();
            let process = command.spawn()?;
            launched += start.elapsed();
            let output = process.wait()?;
            completed += start.elapsed();
            assert!(output.success() && output.streams_closed, "the Windows benchmark child did not finish cleanly");
        }

        println!("windows-spawn: {runs} runs, {:?} mean launch", launched / runs);
        println!("windows-run: {runs} runs, {:?} mean completion", completed / runs);
        Ok(())
    }

    fn capture(program: &Path, bytes: usize) -> Result<(), Box<dyn Error>> {
        let data = vec![b'x'; bytes];
        let (ready, start_capture) = mpsc::sync_channel(1);
        let mut process = Command::new(program)
            .args([CHILD, "capture"])
            .stdin(Stdin::Piped)
            .stdout_cap(MIB)
            .on_stderr_line(move |line| {
                if line == READY {
                    let _ = ready.try_send(());
                }
            })
            .timeout(TIMEOUT)
            .spawn()?;
        let mut input = process.take_stdin().ok_or_else(|| io::Error::other("the Windows benchmark child has no input pipe"))?;
        start_capture.recv_timeout(Duration::from_secs(5))?;
        let start = Instant::now();
        input.write_all(&data)?;
        drop(input);
        let output = process.wait()?;
        let elapsed = start.elapsed();
        assert!(output.success() && output.streams_closed, "the Windows benchmark reader did not finish cleanly");
        assert_eq!(output.stdout.total, bytes as u64, "the Windows benchmark lost output bytes");
        assert_eq!(output.stdout.head.len(), MIB);
        assert!(output.stdout.truncated() && !output.stdout.tail.is_empty());
        assert!(output.stdout.head.iter().chain(&output.stdout.tail).all(|&byte| byte == b'x'));

        let mib = bytes as f64 / MIB as f64;
        println!("windows-capture: {} drained bytes in {elapsed:?}, {:.2} MiB/s", output.stdout.total, mib / elapsed.as_secs_f64());
        Ok(())
    }

    fn child_capture() -> io::Result<()> {
        writeln!(io::stderr().lock(), "{READY}")?;
        let mut output = io::stdout().lock();
        io::copy(&mut io::stdin().lock(), &mut output)?;
        output.flush()
    }
}

#[cfg(not(any(unix, windows)))]
fn main() {
    println!("the process benchmarks run on Unix and Windows");
}
