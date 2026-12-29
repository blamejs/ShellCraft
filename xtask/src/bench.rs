//! `cargo xtask bench`: runs the end-to-end benchmark set, or with `--platform` the benchmarks that
//! measure what only some operating systems can, and writes a report that describes the host and
//! names the commit (AGENTS.md › Benchmarks).
//!
//! Each benchmark is a bench target of a workspace crate, run as
//! `cargo bench --locked --package <crate> --bench <target>`. Its standard output and standard error
//! are shown as it runs and are also written to `<out>/<crate>.<target>.txt`; `<out>/report.json`
//! records each run. The output of a build that fails is kept in `<out>/<crate>.<target>.build.txt`,
//! which the report names. The files of these names that an earlier run left in `<out>` are removed
//! before the first build. With `--quick`, every benchmark gets `--quick` after `--`, which a
//! Criterion-style harness reads as a short run.
//!
//! The xtask runs one benchmark at a time. The main thread copies the child's standard output and a
//! second thread, scoped to the run, copies its standard error; each waits only on its pipe. It is
//! not on a hot path: its cost is one `cargo metadata` call, one build and one run per benchmark.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use craft_xtask::runner;
use serde_json::{Value, json};

/// A bench target of a workspace crate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bench {
    /// The crate's package name.
    pub package: &'static str,
    /// The `[[bench]]` target's name.
    pub target: &'static str,
}

/// A benchmark that measures what only the operating systems in `os` can, such as the cost of a
/// full disk sync on macOS or ConPTY throughput on Windows. `os` holds `std::env::consts::OS`
/// values: `macos`, `windows` or `linux`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlatformBench {
    pub bench: Bench,
    pub os: &'static [&'static str],
}

/// The end-to-end set. It is for throughput into the grid, keystroke latency under a flood, idle
/// CPU with many sessions, damage-frame encoding and journal sealing. The pull request that
/// adds one adds its row here, in order by package and target.
const END_TO_END: &[Bench] = &[
    Bench { package: "craft-journal", target: "frames" },
    Bench { package: "craft-term-grid", target: "feed" },
    Bench { package: "craft-term-grid", target: "grid" },
    Bench { package: "shellcraft-model", target: "lifecycle" },
    Bench { package: "shellcraft-proto", target: "damage_sequence" },
];

/// The platform set, which `cargo xtask bench --platform` runs on the operating systems each row
/// names. The pull request that adds one of these benchmarks adds its row here, in order by package
/// and target.
const PLATFORM: &[PlatformBench] = &[
    PlatformBench { bench: Bench { package: "craft-process", target: "process" }, os: &["linux", "macos", "windows"] },
    PlatformBench { bench: Bench { package: "craft-pty", target: "pty" }, os: &["linux", "macos", "windows"] },
    PlatformBench { bench: Bench { package: "shellcraft-host-core", target: "session" }, os: &["linux", "windows"] },
];

/// The environment variable whose value the report records as the host's name.
const HOST_LABEL: &str = "BENCH_HOST";

pub const USAGE: &str = "\
usage: cargo xtask bench [--quick] [--platform] [--out <dir>]

  --quick      a short run: every benchmark gets `--quick` after `--`
  --platform   the benchmarks for this operating system's own measurements instead of the
               end-to-end set
  --out <dir>  where the report and the output of each benchmark go, relative to the workspace
               (default: bench/ in Cargo's target folder)

The report names the host by the value of BENCH_HOST when it is set.
";

/// The options of `cargo xtask bench`.
#[derive(Debug, Default, PartialEq, Eq)]
struct Options {
    quick: bool,
    platform: bool,
    out: Option<PathBuf>,
    help: bool,
}

/// One benchmark run, as the report records it. `seconds` and `output` are `None` when the
/// benchmark failed to build or its run did not start. `build_output` names the file that holds the
/// output of a build that started and failed.
#[derive(Debug)]
struct Run {
    bench: Bench,
    passed: bool,
    seconds: Option<f64>,
    output: Option<String>,
    build_output: Option<String>,
    error: Option<String>,
}

/// `cargo xtask bench [--quick] [--platform] [--out <dir>]`.
pub fn run(root: &Path, args: &[OsString]) -> Result<(), String> {
    run_sets(root, args, END_TO_END, PLATFORM)
}

/// `run` with the end-to-end set `end_to_end` and the platform set `platform`.
fn run_sets(root: &Path, args: &[OsString], end_to_end: &[Bench], platform: &[PlatformBench]) -> Result<(), String> {
    let options = parse(args)?;
    if options.help {
        let _ = io::stdout().write_all(USAGE.as_bytes());
        return Ok(());
    }
    let duplicates = duplicate_rows(end_to_end, platform);
    if !duplicates.is_empty() {
        return Err(format!("bench: these benchmarks are listed more than once in xtask/src/bench.rs: {}", duplicates.join(", ")));
    }
    let metadata = no_deps_metadata(root)?;
    let targets = bench_targets(&metadata)?;
    let missing = missing_targets(end_to_end, platform, &targets);
    if !missing.is_empty() {
        return Err(format!(
            "bench: these benchmarks are listed in xtask/src/bench.rs but are not bench targets in the workspace: {}",
            missing.join(", ")
        ));
    }
    let set = select(&options, std::env::consts::OS, end_to_end, platform);
    let out = match &options.out {
        Some(dir) => out_dir(root, dir)?,
        None => target_directory(&metadata)?.join("bench"),
    };
    run_set(root, &options, &set, &out, &mut io::stdout(), || runner::cargo(root))
}

/// The folder `--out <dir>` names: `dir` itself when it is absolute, otherwise `dir` in the
/// workspace, whichever folder the xtask was started from. A Windows path that names only a drive
/// (`C:results`) or only a root (`\results`) is an error.
fn out_dir(root: &Path, dir: &Path) -> Result<PathBuf, String> {
    if !dir.is_absolute() && matches!(dir.components().next(), Some(Component::Prefix(_) | Component::RootDir)) {
        return Err(format!("bench: `--out {}` needs a folder relative to the workspace or a full absolute path", dir.display()));
    }
    Ok(root.join(dir))
}

/// Removes the files that an earlier run left in `out`: the report at `report`, and the output and
/// the build log of each benchmark of `set`. Fails when one of them cannot be removed. The report
/// goes first, so that a report left in place still has the outputs it names.
fn remove_earlier_results(out: &Path, report: &Path, set: &[Bench]) -> Result<(), String> {
    let remove = |path: &Path| match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(format!("bench: {}: an earlier run's file cannot be removed: {e}", path.display())),
        _ => Ok(()),
    };
    remove(report)?;
    for bench in set {
        remove(&out.join(run_log(bench)))?;
        // A folder here is not an earlier run's log, and a build that passes needs no log.
        let log = out.join(build_log(bench));
        if !std::fs::symlink_metadata(&log).is_ok_and(|m| m.is_dir()) {
            remove(&log)?;
        }
    }
    Ok(())
}

/// Removes the results of an earlier run from `out`, builds and runs each benchmark of `set` in
/// turn, writes `<out>/report.json`, then writes a line per benchmark to `notices`, and fails when
/// a benchmark failed. `cargo` gives the `cargo` command the build and the run add their arguments
/// to. Each benchmark is built first, with `--no-run`; the build's output is held in memory and
/// written to `<out>/<crate>.<target>.build.txt` only when the build fails. Its time is that of the
/// second `cargo bench` command, which checks that the build is current and runs the benchmark.
fn run_set(root: &Path, options: &Options, set: &[Bench], out: &Path, notices: &mut impl Write, cargo: impl Fn() -> Command) -> Result<(), String> {
    let commit = commit(root);
    let host = host(std::env::var(HOST_LABEL).ok());
    std::fs::create_dir_all(out).map_err(|e| format!("bench: {}: {e}", out.display()))?;
    let path = out.join("report.json");
    remove_earlier_results(out, &path, set)?;
    let mut runs = Vec::with_capacity(set.len());
    for bench in set {
        let mut build = cargo();
        build.args(bench_args(bench, Phase::Build));
        if let Err(failure) = build_captured(build, &bench_label(bench, Phase::Build)) {
            let (build_output, error) = keep_build_output(out, bench, failure);
            runs.push(Run { bench: *bench, passed: false, seconds: None, output: None, build_output, error: Some(error) });
            continue;
        }
        let output = run_log(bench);
        let phase = Phase::Run { quick: options.quick };
        let mut run = cargo();
        run.args(bench_args(bench, phase));
        let started = Instant::now();
        let result = run_captured(run, &bench_label(bench, phase), &out.join(&output));
        let seconds = started.elapsed().as_secs_f64();
        runs.push(match result {
            Ok(()) => Run { bench: *bench, passed: true, seconds: Some(seconds), output: Some(output), build_output: None, error: None },
            Err(Failure { message, started: true }) => {
                Run { bench: *bench, passed: false, seconds: Some(seconds), output: Some(output), build_output: None, error: Some(message) }
            }
            Err(Failure { message, started: false }) => {
                Run { bench: *bench, passed: false, seconds: None, output: None, build_output: None, error: Some(message) }
            }
        });
    }
    let report = report(options, &host, &commit, &runs);
    let text = serde_json::to_string_pretty(&report).map_err(|e| format!("bench: {e}"))?;
    std::fs::write(&path, format!("{text}\n")).map_err(|e| format!("bench: {}: {e}", path.display()))?;
    // The notices repeat what the report holds, so a failed write, for example to a closed
    // standard output, is ignored.
    let name = set_name(options);
    if set.is_empty() {
        let _ = if options.platform {
            writeln!(notices, "bench: the {name} set has no benchmark for {} yet", std::env::consts::OS)
        } else {
            writeln!(notices, "bench: the {name} set has no benchmark yet")
        };
    }
    for run in &runs {
        let error = run.error.as_deref().unwrap_or_default();
        let state = match (run.passed, run.seconds, &run.build_output) {
            (true, Some(s), _) => format!("passed in {s:.1} s"),
            (false, Some(s), _) => format!("failed after {s:.1} s"),
            (_, None, Some(log)) => format!("did not build: {error}; the build output is in {}", out.join(log).display()),
            (_, None, None) => format!("did not run: {error}"),
        };
        let _ = writeln!(notices, "bench: {}/{} {state}", run.bench.package, run.bench.target);
    }
    let _ = writeln!(notices, "bench: wrote {}", path.display());
    let failed: Vec<String> = runs.iter().filter(|r| !r.passed).map(|r| format!("{}/{}", r.bench.package, r.bench.target)).collect();
    if failed.is_empty() { Ok(()) } else { Err(format!("bench: {} of {} benchmarks failed: {}", failed.len(), runs.len(), failed.join(", "))) }
}

fn parse(args: &[OsString]) -> Result<Options, String> {
    let mut options = Options::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("--help" | "-h") => options.help = true,
            Some("--quick") if !options.quick => options.quick = true,
            Some("--platform") if !options.platform => options.platform = true,
            Some("--out") if options.out.is_none() => match it.next() {
                Some(dir) if !dir.is_empty() && !dir.to_string_lossy().starts_with('-') => options.out = Some(PathBuf::from(dir)),
                _ => return Err(format!("`--out` needs a folder\n\n{USAGE}")),
            },
            Some(flag @ ("--quick" | "--platform" | "--out")) => return Err(format!("`{flag}` is given more than once\n\n{USAGE}")),
            _ => return Err(format!("unknown argument `{}`\n\n{USAGE}", arg.to_string_lossy())),
        }
    }
    Ok(options)
}

/// The benchmarks to run: the end-to-end set, or with `--platform` the platform benchmarks for `os`.
fn select(options: &Options, os: &str, end_to_end: &[Bench], platform: &[PlatformBench]) -> Vec<Bench> {
    if options.platform { platform.iter().filter(|p| p.os.contains(&os)).map(|p| p.bench).collect() } else { end_to_end.to_vec() }
}

fn set_name(options: &Options) -> &'static str {
    if options.platform { "platform" } else { "end-to-end" }
}

/// The benchmarks that a set lists more than once, as `package/target`, each named once.
fn duplicate_rows(end_to_end: &[Bench], platform: &[PlatformBench]) -> Vec<String> {
    let platform: Vec<Bench> = platform.iter().map(|p| p.bench).collect();
    let mut found = Vec::new();
    for set in [end_to_end, &platform] {
        for (i, b) in set.iter().enumerate() {
            let name = format!("{}/{}", b.package, b.target);
            if set.get(..i).is_some_and(|earlier| earlier.contains(b)) && !found.contains(&name) {
                found.push(name);
            }
        }
    }
    found
}

/// The listed benchmarks, of either set and for every operating system, that are not bench targets
/// in the workspace, as `package/target`.
fn missing_targets(end_to_end: &[Bench], platform: &[PlatformBench], targets: &[(String, String)]) -> Vec<String> {
    end_to_end
        .iter()
        .chain(platform.iter().map(|p| &p.bench))
        .filter(|b| !targets.iter().any(|(package, target)| package == b.package && target == b.target))
        .map(|b| format!("{}/{}", b.package, b.target))
        .collect()
}

/// The `(package, target)` of every bench target in `cargo metadata --no-deps` output.
fn bench_targets(metadata: &[u8]) -> Result<Vec<(String, String)>, String> {
    let value: Value = serde_json::from_slice(metadata).map_err(|e| format!("cargo metadata: {e}"))?;
    let packages = value.get("packages").and_then(Value::as_array).ok_or("cargo metadata: no `packages` list")?;
    let mut found = Vec::new();
    for package in packages {
        let name = package.get("name").and_then(Value::as_str).ok_or("cargo metadata: a package has no name")?;
        let targets = package.get("targets").and_then(Value::as_array).ok_or_else(|| format!("cargo metadata: `{name}` has no `targets` list"))?;
        for target in targets {
            let is_bench = target.get("kind").and_then(Value::as_array).is_some_and(|kinds| kinds.iter().any(|k| k == "bench"));
            if is_bench {
                let target = target.get("name").and_then(Value::as_str).ok_or_else(|| format!("cargo metadata: a target of `{name}` has no name"))?;
                found.push((name.to_owned(), target.to_owned()));
            }
        }
    }
    Ok(found)
}

/// Cargo's target folder, from `cargo metadata` output: `target/` in the workspace unless
/// `CARGO_TARGET_DIR` or the Cargo configuration names another.
fn target_directory(metadata: &[u8]) -> Result<PathBuf, String> {
    let value: Value = serde_json::from_slice(metadata).map_err(|e| format!("cargo metadata: {e}"))?;
    value.get("target_directory").and_then(Value::as_str).map(PathBuf::from).ok_or_else(|| "cargo metadata: no `target_directory`".to_owned())
}

fn no_deps_metadata(root: &Path) -> Result<Vec<u8>, String> {
    let mut c = runner::cargo(root);
    c.args(["metadata", "--no-deps", "--format-version", "1"]);
    let out = c.output().map_err(|e| format!("cargo metadata: failed to spawn: {e}"))?;
    if !out.status.success() {
        return Err(format!("cargo metadata: exited with {}: {}", out.status, String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(out.stdout)
}

/// Which `cargo bench` command a benchmark's arguments are for.
#[derive(Clone, Copy, Debug)]
enum Phase {
    /// The build alone, with `--no-run`.
    Build,
    /// The run, with `--quick` passed to the harness when `quick` is set.
    Run { quick: bool },
}

fn bench_args(bench: &Bench, phase: Phase) -> Vec<&'static str> {
    let mut args = vec!["bench", "--locked", "--package", bench.package, "--bench", bench.target];
    match phase {
        Phase::Build => args.push("--no-run"),
        Phase::Run { quick: true } => args.extend(["--", "--quick"]),
        Phase::Run { quick: false } => {}
    }
    args
}

fn bench_label(bench: &Bench, phase: Phase) -> String {
    format!("cargo {}", bench_args(bench, phase).join(" "))
}

/// Why a benchmark run failed, and whether its process started.
#[derive(Debug)]
struct Failure {
    message: String,
    started: bool,
}

/// Why a benchmark's build failed, whether its process started, and what it printed.
#[derive(Debug)]
struct BuildFailure {
    message: String,
    started: bool,
    output: Vec<u8>,
}

/// The name of the file in the results folder that holds the output of `bench`'s run.
fn run_log(bench: &Bench) -> String {
    format!("{}.{}.txt", bench.package, bench.target)
}

/// The name of the file in the results folder that holds the output of `bench`'s failed build.
fn build_log(bench: &Bench) -> String {
    format!("{}.{}.build.txt", bench.package, bench.target)
}

/// How many bytes of a build's output are kept in memory for its build log.
const BUILD_OUTPUT_LIMIT: usize = 8 << 20;

/// A writer that keeps at most `limit` bytes of what is written to it: the first half and the
/// latest half, so that both the start of a build's output and the errors it ends with are kept.
/// It counts the bytes between them that it drops. A write never fails.
struct Capped {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    head_limit: usize,
    tail_limit: usize,
    dropped: u64,
}

impl Capped {
    fn new(limit: usize) -> Self {
        let head_limit = limit / 2;
        Capped { head: Vec::new(), tail: VecDeque::new(), head_limit, tail_limit: limit - head_limit, dropped: 0 }
    }

    /// The kept bytes, with a line between the first and the latest ones that counts the dropped
    /// bytes when there are any.
    fn into_output(self) -> Vec<u8> {
        let mut output = self.head;
        if self.dropped > 0 {
            output.extend_from_slice(format!("\n[{} bytes of the build's output were not kept]\n", self.dropped).as_bytes());
        }
        output.extend(self.tail);
        output
    }
}

impl Write for Capped {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let (head, rest) = buf.split_at(self.head_limit.saturating_sub(self.head.len()).min(buf.len()));
        self.head.extend_from_slice(head);
        // Bytes of `rest` before its last `tail_limit` would only pass through the tail.
        let (skipped, rest) = rest.split_at(rest.len().saturating_sub(self.tail_limit));
        self.tail.extend(rest);
        let over = self.tail.len().saturating_sub(self.tail_limit);
        self.tail.drain(..over);
        let dropped = skipped.len().saturating_add(over);
        self.dropped = self.dropped.saturating_add(u64::try_from(dropped).unwrap_or(u64::MAX));
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Runs the build `cmd` with its standard output and standard error copied to this process's and
/// kept in memory, up to [`BUILD_OUTPUT_LIMIT`] bytes, and fails with that output when the build
/// cannot be started or exits with a failure status. A build that exits with a success status
/// passes, whatever happened to the copy.
fn build_captured(cmd: Command, label: &str) -> Result<(), BuildFailure> {
    let _ = writeln!(io::stderr(), "$ {label}");
    let output = Mutex::new(Capped::new(BUILD_OUTPUT_LIMIT));
    let ran = run_copied(cmd, label, &output);
    let output = output.into_inner().unwrap_or_else(PoisonError::into_inner).into_output();
    match ran {
        Ok((status, _)) if status.success() => Ok(()),
        Ok((status, Err(CopyError::Read(e)))) => {
            Err(BuildFailure { message: format!("{label}: exited with {status} after reading its output failed: {e}"), started: true, output })
        }
        Ok((status, _)) => Err(BuildFailure { message: format!("{label}: exited with {status}"), started: true, output }),
        Err(Failure { message, started }) => Err(BuildFailure { message, started, output }),
    }
}

/// Writes the output of a failed build to [`build_log`] in `out`, and returns that file's name when
/// it was written, with the build's error. A build that did not start has no output to keep. When
/// the file cannot be written, the error says so and no file is named.
fn keep_build_output(out: &Path, bench: &Bench, failure: BuildFailure) -> (Option<String>, String) {
    if !failure.started {
        return (None, failure.message);
    }
    let name = build_log(bench);
    let path = out.join(&name);
    match std::fs::write(&path, &failure.output) {
        Ok(()) => (Some(name), failure.message),
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            (None, format!("{}; its output was not kept: {}: {e}", failure.message, path.display()))
        }
    }
}

/// Why copying a pipe stopped.
#[derive(Debug)]
enum CopyError {
    /// Reading the pipe failed, so the child may still be writing to it.
    Read(io::Error),
    /// Writing to the file failed; the pipe was read to its end.
    Write(io::Error),
}

/// Runs `cmd` with its standard output and standard error copied to this process's and to `log`,
/// and fails when it cannot be started or exits with a failure status. When it does not start,
/// `log` is removed.
fn run_captured(cmd: Command, label: &str, log: &Path) -> Result<(), Failure> {
    let _ = writeln!(io::stderr(), "$ {label}");
    let file = File::create(log).map_err(|e| Failure { message: format!("{}: {e}", log.display()), started: false })?;
    let file = Mutex::new(file);
    let ran = run_copied(cmd, label, &file);
    let flushed = file.into_inner().unwrap_or_else(PoisonError::into_inner).flush();
    let (status, copied) = match ran {
        Ok(ran) => ran,
        Err(failure) => {
            if !failure.started {
                let _ = std::fs::remove_file(log);
            }
            return Err(failure);
        }
    };
    match copied.and(flushed.map_err(CopyError::Write)) {
        Err(CopyError::Read(e)) => Err(Failure { message: format!("{label}: reading the output: {e}"), started: true }),
        Err(CopyError::Write(e)) => Err(Failure { message: format!("{}: {e}", log.display()), started: true }),
        Ok(()) if status.success() => Ok(()),
        Ok(()) => Err(Failure { message: format!("{label}: exited with {status}"), started: true }),
    }
}

/// Runs `cmd` with its standard output and standard error copied to this process's and to `sink`,
/// and returns its exit status and how the copy ended. Fails when it cannot be started or waited
/// for.
fn run_copied(mut cmd: Command, label: &str, sink: &Mutex<impl Write + Send>) -> Result<(ExitStatus, Result<(), CopyError>), Failure> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| Failure { message: format!("{label}: failed to spawn: {e}"), started: false })?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let copied = std::thread::scope(|scope| {
        let errors = scope.spawn(|| stderr.map_or(Ok(()), |mut pipe| copy_output(&mut pipe, &mut io::stderr(), sink)));
        let output = stdout.map_or(Ok(()), |mut pipe| copy_output(&mut pipe, &mut io::stdout(), sink));
        let errors = errors.join().unwrap_or_else(|_| Err(CopyError::Read(io::Error::other("the copy of the error output stopped"))));
        output.and(errors)
    });
    if let Err(CopyError::Read(_)) = copied {
        // The child may still be writing; end it so that the wait below returns.
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| Failure { message: format!("{label}: {e}"), started: true })?;
    Ok((status, copied))
}

/// Copies `pipe` to `echo` and to `file` until the pipe closes. Once `echo` fails, for example
/// because it was closed, the copy goes on to `file` alone; once `file` fails, the pipe is still
/// read to its end and echoed, and the write error is returned.
fn copy_output(pipe: &mut impl Read, echo: &mut impl Write, file: &Mutex<impl Write>) -> Result<(), CopyError> {
    let mut buf = [0u8; 8192];
    let mut echoing = true;
    let mut written = Ok(());
    loop {
        let n = match pipe.read(&mut buf) {
            Ok(0) => return written.map_err(CopyError::Write),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(CopyError::Read(e)),
        };
        let chunk = buf.get(..n).unwrap_or_default();
        if echoing && echo.write_all(chunk).and_then(|()| echo.flush()).is_err() {
            echoing = false;
        }
        if written.is_ok() {
            written = file.lock().unwrap_or_else(PoisonError::into_inner).write_all(chunk);
        }
    }
}

/// The machine the benchmarks ran on: its operating system, architecture and CPU count, and as its
/// name the `label` from `BENCH_HOST` when that is set and not blank.
fn host(label: Option<String>) -> Value {
    json!({
        "name": label.map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "cpus": std::thread::available_parallelism().map(|n| n.get()).ok(),
    })
}

/// The commit the benchmarks ran on, and whether tracked files differ from it.
fn commit(root: &Path) -> Value {
    let git = |args: &[&str]| {
        let out = Command::new("git").arg("-C").arg(root).args(args).output().ok().filter(|o| o.status.success())?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let sha = git(&["rev-parse", "--verify", "HEAD"]).filter(|s| !s.is_empty());
    let dirty = sha.as_ref().and_then(|_| git(&["status", "--porcelain", "--untracked-files=no"])).map(|s| !s.is_empty());
    json!({ "sha": sha, "dirty": dirty })
}

fn report(options: &Options, host: &Value, commit: &Value, runs: &[Run]) -> Value {
    let benchmarks: Vec<Value> = runs
        .iter()
        .map(|r| {
            json!({
                "package": r.bench.package,
                "target": r.bench.target,
                "status": if r.passed { "passed" } else { "failed" },
                "seconds": r.seconds,
                "output": r.output,
                "build_output": r.build_output,
                "error": r.error,
            })
        })
        .collect();
    json!({
        "set": set_name(options),
        "quick": options.quick,
        "host": host,
        "commit": commit,
        "benchmarks": benchmarks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    const A: Bench = Bench { package: "craft-a", target: "throughput" };
    const B: Bench = Bench { package: "craft-b", target: "fsync" };
    const C: Bench = Bench { package: "craft-b", target: "conpty" };

    /// A writer that always fails.
    struct Closed;

    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
    }

    /// A reader that hands out `data` a few bytes at a time.
    struct Trickle<'a>(&'a [u8]);

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.len().min(buf.len()).min(3);
            let (head, rest) = self.0.split_at(n);
            buf.get_mut(..n).unwrap().copy_from_slice(head);
            self.0 = rest;
            Ok(n)
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        std::env::temp_dir().join(format!("xtask-bench-{name}-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn parses_the_flags_and_rejects_unknown_repeated_and_incomplete_ones() {
        assert_eq!(parse(&[]).unwrap(), Options::default());
        let all = parse(&args(&["--platform", "--quick", "--out", "x/y"])).unwrap();
        assert_eq!(all, Options { quick: true, platform: true, out: Some(PathBuf::from("x/y")), help: false });
        assert!(parse(&args(&["--quick", "--help"])).unwrap().help);
        assert!(parse(&args(&["-h"])).unwrap().help);
        for bad in [
            &["--fast"][..],
            &["--quick", "--quick"],
            &["--platform", "--platform"],
            &["--out"],
            &["--out", ""],
            &["--out", "--quick"],
            &["--out", "--help"],
            &["--out", "a", "--out", "b"],
            &["extra"],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
    }

    /// The command is run on a workspace that is not the folder the test runs in. A relative
    /// `--out` folder is in that workspace, and an absolute one is used as given.
    #[test]
    fn the_command_writes_its_report_to_the_out_folder_in_the_workspace() {
        let root = temp_dir("out");
        std::fs::create_dir_all(root.join("src")).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n").unwrap();
        std::fs::write(root.join("src/lib.rs"), "").unwrap();
        let absolute = temp_dir("out-elsewhere");
        let folder = root.file_name().unwrap().to_os_string();
        let relative = run_sets(&root, &[OsString::from("--out"), folder.clone()], &[], &[]);
        let given = run_sets(&root, &[OsString::from("--out"), absolute.clone().into_os_string()], &[], &[]);
        let in_workspace = root.join(&folder).join("report.json").is_file();
        let in_cwd = std::env::current_dir().unwrap().join(&folder).join("report.json").is_file();
        let at_absolute = absolute.join("report.json").is_file();
        std::fs::remove_dir_all(&root).unwrap();
        let _ = std::fs::remove_dir_all(&absolute);
        relative.unwrap();
        given.unwrap();
        assert!(in_workspace && !in_cwd);
        assert!(at_absolute);
    }

    #[test]
    fn selects_the_end_to_end_set_or_the_platform_benchmarks_for_this_system() {
        let platform = [PlatformBench { bench: B, os: &["macos"] }, PlatformBench { bench: C, os: &["windows"] }];
        let quick = Options { quick: true, ..Options::default() };
        assert_eq!(select(&quick, "macos", &[A], &platform), [A]);
        let on = Options { platform: true, ..Options::default() };
        assert_eq!(select(&on, "macos", &[A], &platform), [B]);
        assert_eq!(select(&on, "windows", &[A], &platform), [C]);
        assert!(select(&on, "linux", &[A], &platform).is_empty());
        let process = Bench { package: "craft-process", target: "process" };
        for os in ["linux", "macos", "windows"] {
            assert!(select(&on, os, END_TO_END, PLATFORM).contains(&process), "{os} is missing the ordinary process benchmark");
        }
    }

    #[test]
    fn a_listed_benchmark_that_is_not_a_bench_target_is_reported() {
        let targets = vec![("craft-a".to_owned(), "throughput".to_owned()), ("craft-b".to_owned(), "fsync".to_owned())];
        let platform = [PlatformBench { bench: B, os: &["macos"] }, PlatformBench { bench: C, os: &["windows"] }];
        assert_eq!(missing_targets(&[A], &platform, &targets), ["craft-b/conpty"]);
        assert!(missing_targets(&[A], &platform[..1], &targets).is_empty());
    }

    #[test]
    fn a_benchmark_listed_twice_in_one_set_is_reported_once() {
        let platform = [PlatformBench { bench: B, os: &["macos"] }, PlatformBench { bench: B, os: &["windows"] }];
        assert_eq!(duplicate_rows(&[A, C, A, A], &platform), ["craft-a/throughput", "craft-b/fsync"]);
        assert!(duplicate_rows(&[A, B], &[PlatformBench { bench: A, os: &["macos"] }]).is_empty());
    }

    #[test]
    fn reads_bench_targets_from_metadata() {
        let metadata = br#"{"packages":[
            {"name":"craft-a","targets":[{"name":"craft_a","kind":["lib"]},{"name":"throughput","kind":["bench"]}]},
            {"name":"xtask","targets":[{"name":"xtask","kind":["bin"]}]}]}"#;
        assert_eq!(bench_targets(metadata).unwrap(), [("craft-a".to_owned(), "throughput".to_owned())]);
        assert!(bench_targets(br#"{"packages":[{"name":"x"}]}"#).is_err());
        assert!(bench_targets(b"[]").is_err());
        assert_eq!(target_directory(br#"{"packages":[],"target_directory":"/w/out"}"#).unwrap(), PathBuf::from("/w/out"));
        assert!(target_directory(br#"{"packages":[]}"#).is_err());
    }

    #[test]
    fn the_report_names_the_set_the_host_and_the_commit() {
        let runs = [Run {
            bench: A,
            passed: false,
            seconds: Some(1.5),
            output: Some("craft-a.throughput.txt".into()),
            build_output: None,
            error: Some("exited".into()),
        }];
        let commit = json!({ "sha": "abc", "dirty": false });
        let value = report(&Options { quick: true, platform: true, ..Options::default() }, &host(Some(" runner-1 ".into())), &commit, &runs);
        assert_eq!(value["set"], "platform");
        assert_eq!(value["quick"], true);
        assert_eq!(value["host"]["os"], std::env::consts::OS);
        assert_eq!(value["host"]["name"], "runner-1");
        assert_eq!(value["commit"]["sha"], "abc");
        assert_eq!(value["benchmarks"][0]["status"], "failed");
        assert_eq!(value["benchmarks"][0]["output"], "craft-a.throughput.txt");
    }

    #[test]
    fn the_host_has_no_name_unless_one_is_given() {
        assert_eq!(host(None)["name"], Value::Null);
        assert_eq!(host(Some("  ".into()))["name"], Value::Null);
        assert_eq!(host(None)["arch"], std::env::consts::ARCH);
    }

    #[test]
    fn the_copy_goes_on_to_the_file_when_the_echo_fails() {
        let file = Mutex::new(Vec::new());
        copy_output(&mut Trickle(b"one two three"), &mut Closed, &file).unwrap();
        assert_eq!(file.into_inner().unwrap(), b"one two three");
    }

    #[test]
    fn a_failing_file_still_reads_the_pipe_to_its_end_and_reports_the_write() {
        let mut echo = Vec::new();
        let result = copy_output(&mut Trickle(b"one two three"), &mut echo, &Mutex::new(Closed));
        assert!(matches!(result, Err(CopyError::Write(_))), "{result:?}");
        assert_eq!(echo, b"one two three");
    }

    #[test]
    fn a_run_that_does_not_start_leaves_no_output_file() {
        let dir = temp_dir("spawn");
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("x.txt");
        let result = run_captured(Command::new(dir.join("no-such-program")), "no-such-program", &log);
        let exists = log.exists();
        std::fs::remove_dir_all(&dir).unwrap();
        let failure = result.unwrap_err();
        assert!(!failure.started, "{failure:?}");
        assert!(!exists);
    }

    /// The results of an earlier run are gone before the first command, those of the second benchmark
    /// included, and a benchmark that fails to build leaves no output behind.
    #[test]
    fn a_failed_build_leaves_no_results_of_an_earlier_run() {
        let out = temp_dir("earlier");
        std::fs::create_dir_all(&out).unwrap();
        let earlier = [out.join("report.json"), out.join(run_log(&A)), out.join(run_log(&B)), out.join(build_log(&B))];
        for path in &earlier {
            std::fs::write(path, "earlier").unwrap();
        }
        let left_at_start = std::cell::OnceCell::new();
        let result = run_set(Path::new("."), &Options::default(), &[A, B], &out, &mut io::sink(), || {
            left_at_start.get_or_init(|| earlier.iter().filter(|p| p.exists()).cloned().collect::<Vec<_>>());
            Command::new(out.join("no-such-program"))
        });
        let outputs: Vec<bool> = [A, B].iter().map(|b| out.join(run_log(b)).exists()).collect();
        let report: Value = serde_json::from_str(&std::fs::read_to_string(out.join("report.json")).unwrap_or_default()).unwrap_or_default();
        std::fs::remove_dir_all(&out).unwrap();
        assert!(result.is_err());
        assert_eq!(left_at_start.into_inner(), Some(Vec::new()));
        assert_eq!(outputs, [false, false]);
        assert_eq!(report["benchmarks"][0]["status"], "failed");
    }

    /// A folder where a benchmark's output goes stands for a file that cannot be removed.
    #[test]
    fn an_earlier_output_that_cannot_be_removed_stops_the_run_before_the_first_build() {
        let out = temp_dir("kept");
        let kept = out.join(run_log(&B));
        std::fs::create_dir_all(&kept).unwrap();
        std::fs::write(out.join("report.json"), "earlier").unwrap();
        let started = std::cell::Cell::new(false);
        let result = run_set(Path::new("."), &Options::default(), &[A, B], &out, &mut io::sink(), || {
            started.set(true);
            Command::new(out.join("no-such-program"))
        });
        let reported = out.join("report.json").exists();
        std::fs::remove_dir_all(&out).unwrap();
        let err = result.unwrap_err();
        assert!(err.contains(&kept.display().to_string()), "{err}");
        assert!(!started.get() && !reported);
    }

    #[test]
    fn a_build_output_past_the_limit_keeps_its_start_and_its_end_and_counts_the_cut() {
        let mut capped = Capped::new(8);
        for chunk in [&b"123"[..], b"456789abcdefgh", b"ij", b"klmn"] {
            capped.write_all(chunk).unwrap();
        }
        let output = String::from_utf8(capped.into_output()).unwrap();
        assert!(output.starts_with("1234\n") && output.ends_with("\nklmn"), "{output}");
        assert!(output.contains("[15 bytes"), "{output}");
        let mut under = Capped::new(8);
        under.write_all(b"1234").unwrap();
        assert_eq!(under.into_output(), b"1234");
    }

    /// Runs `script` with `sh` in place of `cargo` for benchmark `A`, with a folder where its build
    /// log goes so that the log cannot be written, and returns the result and the report.
    #[cfg(unix)]
    fn run_with_unwritable_build_log(name: &str, script: &'static str) -> (Result<(), String>, Value) {
        let out = temp_dir(name);
        std::fs::create_dir_all(out.join(build_log(&A))).unwrap();
        let result = run_set(Path::new("."), &Options::default(), &[A], &out, &mut io::sink(), || {
            let mut c = Command::new("sh");
            c.args(["-c", script]);
            c
        });
        let report: Value = serde_json::from_str(&std::fs::read_to_string(out.join("report.json")).unwrap_or_default()).unwrap_or_default();
        std::fs::remove_dir_all(&out).unwrap();
        (result, report)
    }

    #[cfg(unix)]
    #[test]
    fn a_build_that_passes_runs_its_benchmark_when_no_build_log_can_be_written() {
        let (result, report) = run_with_unwritable_build_log("log-pass", "echo output");
        result.unwrap();
        assert_eq!(report["benchmarks"][0]["status"], "passed");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_build_whose_log_cannot_be_written_names_no_log_and_says_why() {
        let (result, report) = run_with_unwritable_build_log("log-fail", "echo compile error >&2; exit 1");
        assert!(result.is_err());
        let benchmark = &report["benchmarks"][0];
        assert_eq!(benchmark["status"], "failed");
        assert_eq!(benchmark["build_output"], Value::Null);
        let error = benchmark["error"].as_str().unwrap_or_default();
        assert!(error.contains("exited with") && error.contains("not kept"), "{error}");
    }

    /// A crate with three bench targets: `ok` prints its arguments, `bad` prints them and a line on
    /// standard error and exits with status 3, and `broken` does not compile. Each one is tried, the
    /// report records all three and names the file that holds `broken`'s compiler errors, and the
    /// run fails. A full run of `ok` afterward passes no `--quick`,
    /// and without `Cargo.lock` the run fails and does not write one.
    #[test]
    fn runs_each_benchmark_records_its_output_and_fails_when_one_fails() {
        let root = temp_dir("fixture");
        std::fs::create_dir(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [[bench]]\nname = \"ok\"\nharness = false\n\n[[bench]]\nname = \"bad\"\nharness = false\n\n\
             [[bench]]\nname = \"broken\"\nharness = false\n",
        );
        write("src/lib.rs", "");
        let main = "fn main() { let a: Vec<String> = std::env::args().skip(1).collect(); println!(\"args: {}\", a.join(\" \")); }";
        write("benches/ok.rs", main);
        write("benches/bad.rs", &main.replace("); }", "); eprintln!(\"bad: gave up\"); std::process::exit(3); }"));
        write("benches/broken.rs", "fn main() { not_defined(); }");
        let mut lock = runner::cargo(&root);
        lock.args(["generate-lockfile", "--offline"]);
        assert!(lock.output().unwrap().status.success());
        let ok = Bench { package: "demo", target: "ok" };
        let bad = Bench { package: "demo", target: "bad" };
        let broken = Bench { package: "demo", target: "broken" };
        let out = root.join("results");
        let options = Options { quick: true, ..Options::default() };
        let result = run_set(&root, &options, &[ok, broken, bad], &out, &mut io::sink(), || {
            let mut c = runner::cargo(&root);
            c.env("CARGO_TARGET_DIR", root.join("target")).env_remove("CARGO_BUILD_BUILD_DIR");
            c
        });
        let ok_output = std::fs::read_to_string(out.join("demo.ok.txt")).unwrap_or_default();
        let bad_output = std::fs::read_to_string(out.join("demo.bad.txt")).unwrap_or_default();
        let report: Value = serde_json::from_str(&std::fs::read_to_string(out.join("report.json")).unwrap_or_default()).unwrap_or_default();
        let full_out = root.join("full");
        let broken_build = std::fs::read_to_string(out.join("demo.broken.build.txt")).unwrap_or_default();
        let ok_build_kept = out.join("demo.ok.build.txt").exists();
        let full = run_set(&root, &Options::default(), &[ok], &full_out, &mut io::sink(), || {
            let mut c = runner::cargo(&root);
            c.env("CARGO_TARGET_DIR", root.join("target")).env_remove("CARGO_BUILD_BUILD_DIR");
            c
        });
        let full_output = std::fs::read_to_string(full_out.join("demo.ok.txt")).unwrap_or_default();
        std::fs::remove_file(root.join("Cargo.lock")).unwrap();
        let unlocked = run_set(&root, &Options::default(), &[ok], &root.join("unlocked"), &mut io::sink(), || {
            let mut c = runner::cargo(&root);
            c.env("CARGO_TARGET_DIR", root.join("target")).env_remove("CARGO_BUILD_BUILD_DIR");
            c
        });
        let lock_written = root.join("Cargo.lock").exists();
        std::fs::remove_dir_all(&root).unwrap();
        let err = result.unwrap_err();
        assert!(err.contains("2 of 3") && err.contains("demo/broken, demo/bad"), "{err}");
        assert!(ok_output.contains("args:") && ok_output.contains("--quick"), "{ok_output}");
        assert!(full.is_ok() && full_output.contains("args:") && !full_output.contains("--quick"), "{full:?} {full_output}");
        assert!(unlocked.is_err() && !lock_written, "{unlocked:?}");
        assert!(bad_output.contains("--quick") && bad_output.contains("bad: gave up"), "{bad_output}");
        assert_eq!(report["set"], "end-to-end");
        let statuses: Vec<&Value> = (0..3).map(|i| &report["benchmarks"][i]["status"]).collect();
        assert_eq!(statuses, ["passed", "failed", "failed"]);
        assert_eq!(report["benchmarks"][1]["output"], Value::Null);
        assert_eq!(report["benchmarks"][1]["seconds"], Value::Null);
        assert_eq!(report["benchmarks"][1]["build_output"], "demo.broken.build.txt");
        assert!(broken_build.contains("not_defined"), "{broken_build}");
        assert_eq!(report["benchmarks"][0]["build_output"], Value::Null);
        assert!(!ok_build_kept);
        assert_eq!(report["benchmarks"][2]["output"], "demo.bad.txt");
        assert_eq!(report["benchmarks"].as_array().map(Vec::len), Some(3));
        let commit = report["commit"].as_object();
        assert!(commit.is_some_and(|c| c.contains_key("sha") && c.contains_key("dirty")), "{report}");
        assert_eq!(report["host"]["os"], std::env::consts::OS);
    }

    /// The notices go to a closed output, as when standard output is a pipe whose reader has exited;
    /// the report is still written and the run passes.
    #[test]
    fn an_empty_set_writes_a_report_with_no_benchmarks_when_the_notices_cannot_be_printed() {
        let out = temp_dir("empty");
        let options = Options { platform: true, ..Options::default() };
        let result = run_set(Path::new("."), &options, &[], &out, &mut Closed, || Command::new("cargo"));
        let report: Value = serde_json::from_str(&std::fs::read_to_string(out.join("report.json")).unwrap_or_default()).unwrap_or_default();
        std::fs::remove_dir_all(&out).unwrap();
        result.unwrap();
        assert_eq!(report["set"], "platform");
        assert_eq!(report["benchmarks"], json!([]));
    }
}
