//! `cargo xtask bench`: runs the end-to-end benchmark set, or with `--platform` the benchmarks that
//! measure what only some operating systems can, and writes a report that names the host and the
//! commit (AGENTS.md › Benchmarks).
//!
//! Each benchmark is a bench target of a workspace crate, run as
//! `cargo bench --locked --package <crate> --bench <target>`. Its output is shown as it runs and is
//! also written to `<out>/<crate>.<target>.txt`; `<out>/report.json` records each run. With
//! `--quick`, every benchmark gets `--quick` after `--`, which a Criterion-style harness reads as a
//! short run.
//!
//! The xtask runs one benchmark at a time on its own thread and waits only on the child's output
//! pipe. It is not on a hot path: its cost is one `cargo metadata` call, one build and one run per
//! benchmark.

use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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

/// The end-to-end set: throughput into the grid, keystroke latency under a flood, idle CPU with
/// many sessions, damage-frame encoding and journal sealing. The pull request that adds one of these
/// benchmarks adds its row here, in order by package and target.
const END_TO_END: &[Bench] = &[];

/// The platform set, which `cargo xtask bench --platform` runs on the CI gate's macOS and Windows
/// legs. The pull request that adds one of these benchmarks adds its row here, in order by package
/// and target.
const PLATFORM: &[PlatformBench] = &[];

pub const USAGE: &str = "\
usage: cargo xtask bench [--quick] [--platform] [--out <dir>]

  --quick      a short run: every benchmark gets `--quick` after `--`
  --platform   the benchmarks for this operating system's own measurements instead of the
               end-to-end set
  --out <dir>  where the report and the output of each benchmark go (default: bench/ in
               Cargo's target folder)
";

/// The options of `cargo xtask bench`.
#[derive(Debug, Default, PartialEq, Eq)]
struct Options {
    quick: bool,
    platform: bool,
    out: Option<PathBuf>,
}

/// One benchmark run, as the report records it. `seconds` and `output` are `None` when the
/// benchmark failed to build.
#[derive(Debug)]
struct Run {
    bench: Bench,
    passed: bool,
    seconds: Option<f64>,
    output: Option<String>,
    error: Option<String>,
}

/// `cargo xtask bench [--quick] [--platform] [--out <dir>]`.
pub fn run(root: &Path, args: &[OsString]) -> Result<(), String> {
    let options = parse(args)?;
    let metadata = no_deps_metadata(root)?;
    let targets = bench_targets(&metadata)?;
    let missing = missing_targets(END_TO_END, PLATFORM, &targets);
    if !missing.is_empty() {
        return Err(format!(
            "bench: these benchmarks are listed in xtask/src/bench.rs but are not bench targets in the workspace: {}",
            missing.join(", ")
        ));
    }
    let set = select(&options, std::env::consts::OS, END_TO_END, PLATFORM);
    let out = match &options.out {
        Some(dir) => dir.clone(),
        None => target_directory(&metadata)?.join("bench"),
    };
    run_set(root, &options, &set, &out, || runner::cargo(root))
}

/// Builds and runs each benchmark of `set` in turn, writes `<out>/report.json`, and fails when a
/// benchmark failed. `cargo` gives the `cargo` command the build and the run add their arguments to.
/// A benchmark's time is that of its run alone: it is built first, with `--no-run`.
fn run_set(root: &Path, options: &Options, set: &[Bench], out: &Path, cargo: impl Fn() -> Command) -> Result<(), String> {
    std::fs::create_dir_all(out).map_err(|e| format!("bench: {}: {e}", out.display()))?;
    let name = set_name(options);
    if set.is_empty() {
        if options.platform {
            println!("bench: the {name} set has no benchmark for {} yet", std::env::consts::OS);
        } else {
            println!("bench: the {name} set has no benchmark yet");
        }
    }
    let mut runs = Vec::with_capacity(set.len());
    for bench in set {
        let mut build = cargo();
        build.args(bench_args(bench, Phase::Build));
        if let Err(e) = runner::run(build, &bench_label(bench, Phase::Build)) {
            runs.push(Run { bench: *bench, passed: false, seconds: None, output: None, error: Some(e) });
            continue;
        }
        let output = format!("{}.{}.txt", bench.package, bench.target);
        let phase = Phase::Run { quick: options.quick };
        let mut run = cargo();
        run.args(bench_args(bench, phase));
        let started = Instant::now();
        let result = run_captured(run, &bench_label(bench, phase), &out.join(&output));
        let seconds = Some(started.elapsed().as_secs_f64());
        runs.push(Run { bench: *bench, passed: result.is_ok(), seconds, output: Some(output), error: result.err() });
    }
    let report = report(options, &host(), &commit(root), &runs);
    let path = out.join("report.json");
    let text = serde_json::to_string_pretty(&report).map_err(|e| format!("bench: {e}"))?;
    std::fs::write(&path, format!("{text}\n")).map_err(|e| format!("bench: {}: {e}", path.display()))?;
    for run in &runs {
        let state = match (run.passed, run.seconds) {
            (true, Some(s)) => format!("passed in {s:.1} s"),
            (false, Some(s)) => format!("failed after {s:.1} s"),
            (_, None) => "failed to build".to_owned(),
        };
        println!("bench: {}/{} {state}", run.bench.package, run.bench.target);
    }
    println!("bench: wrote {}", path.display());
    let failed: Vec<String> = runs.iter().filter(|r| !r.passed).map(|r| format!("{}/{}", r.bench.package, r.bench.target)).collect();
    if failed.is_empty() { Ok(()) } else { Err(format!("bench: {} of {} benchmarks failed: {}", failed.len(), runs.len(), failed.join(", "))) }
}

fn parse(args: &[OsString]) -> Result<Options, String> {
    let mut options = Options::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("--quick") if !options.quick => options.quick = true,
            Some("--platform") if !options.platform => options.platform = true,
            Some("--out") if options.out.is_none() => match it.next() {
                Some(dir) if !dir.is_empty() => options.out = Some(PathBuf::from(dir)),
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

/// Runs `cmd` with its standard output copied to this process's standard output and to `log`, and
/// fails when it cannot be started or exits with a failure status.
fn run_captured(mut cmd: Command, label: &str, log: &Path) -> Result<(), String> {
    eprintln!("$ {label}");
    let mut file = File::create(log).map_err(|e| format!("{}: {e}", log.display()))?;
    cmd.stdout(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("{label}: failed to spawn: {e}"))?;
    let copied = match child.stdout.take() {
        Some(mut pipe) => copy_output(&mut pipe, &mut file, log),
        None => Err(format!("{label}: no output pipe")),
    };
    if copied.is_err() {
        // The child may still be writing; end it so that the wait below returns.
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| format!("{label}: {e}"))?;
    copied?;
    if status.success() { Ok(()) } else { Err(format!("{label}: exited with {status}")) }
}

/// Copies `pipe` to standard output and to `file` until the pipe closes. Once standard output fails,
/// for example because it was closed, the copy goes on to `file` alone.
fn copy_output(pipe: &mut impl Read, file: &mut File, log: &Path) -> Result<(), String> {
    let mut buf = [0u8; 8192];
    let mut stdout = Some(std::io::stdout());
    loop {
        let n = match pipe.read(&mut buf) {
            Ok(0) => return file.flush().map_err(|e| format!("{}: {e}", log.display())),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("{}: reading the output: {e}", log.display())),
        };
        let chunk = buf.get(..n).unwrap_or_default();
        if let Some(out) = stdout.as_mut()
            && out.write_all(chunk).and_then(|()| out.flush()).is_err()
        {
            stdout = None;
        }
        file.write_all(chunk).map_err(|e| format!("{}: {e}", log.display()))?;
    }
}

/// The machine the benchmarks ran on.
fn host() -> Value {
    let name = ["HOSTNAME", "COMPUTERNAME"].iter().find_map(|key| std::env::var(key).ok().filter(|v| !v.trim().is_empty())).or_else(|| {
        let out = Command::new("hostname").output().ok().filter(|o| o.status.success())?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_owned()).filter(|n| !n.is_empty())
    });
    json!({
        "name": name,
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

    #[test]
    fn parses_the_flags_and_rejects_unknown_repeated_and_incomplete_ones() {
        assert_eq!(parse(&[]).unwrap(), Options::default());
        let all = parse(&args(&["--platform", "--quick", "--out", "x/y"])).unwrap();
        assert_eq!(all, Options { quick: true, platform: true, out: Some(PathBuf::from("x/y")) });
        for bad in [
            &["--fast"][..],
            &["--quick", "--quick"],
            &["--platform", "--platform"],
            &["--out"],
            &["--out", ""],
            &["--out", "a", "--out", "b"],
            &["extra"],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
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
    }

    #[test]
    fn a_listed_benchmark_that_is_not_a_bench_target_is_reported() {
        let targets = vec![("craft-a".to_owned(), "throughput".to_owned()), ("craft-b".to_owned(), "fsync".to_owned())];
        let platform = [PlatformBench { bench: B, os: &["macos"] }, PlatformBench { bench: C, os: &["windows"] }];
        assert_eq!(missing_targets(&[A], &platform, &targets), ["craft-b/conpty"]);
        assert!(missing_targets(&[A], &platform[..1], &targets).is_empty());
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
    fn a_quick_run_passes_quick_to_the_harness() {
        assert_eq!(bench_args(&A, Phase::Run { quick: false }), ["bench", "--locked", "--package", "craft-a", "--bench", "throughput"]);
        assert_eq!(bench_label(&A, Phase::Run { quick: true }), "cargo bench --locked --package craft-a --bench throughput -- --quick");
        assert_eq!(bench_label(&A, Phase::Build), "cargo bench --locked --package craft-a --bench throughput --no-run");
    }

    #[test]
    fn the_report_names_the_set_the_host_and_the_commit() {
        let runs = [Run { bench: A, passed: false, seconds: Some(1.5), output: Some("craft-a.throughput.txt".into()), error: Some("exited".into()) }];
        let commit = json!({ "sha": "abc", "dirty": false });
        let value = report(&Options { quick: true, platform: true, out: None }, &host(), &commit, &runs);
        assert_eq!(value["set"], "platform");
        assert_eq!(value["quick"], true);
        assert_eq!(value["host"]["os"], std::env::consts::OS);
        assert_eq!(value["commit"]["sha"], "abc");
        assert_eq!(value["benchmarks"][0]["status"], "failed");
        assert_eq!(value["benchmarks"][0]["output"], "craft-a.throughput.txt");
    }

    /// A crate with three bench targets: `ok` prints its arguments, `bad` prints them and exits
    /// with status 3, and `broken` does not compile. Each one is tried, the report records all
    /// three, and the run fails.
    #[test]
    fn runs_each_benchmark_records_its_output_and_fails_when_one_fails() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let root = std::env::temp_dir().join(format!("xtask-bench-{}-{nanos}", std::process::id()));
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
        write("benches/bad.rs", &main.replace("); }", "); std::process::exit(3); }"));
        write("benches/broken.rs", "fn main() { not_defined(); }");
        let mut lock = runner::cargo(&root);
        lock.args(["generate-lockfile", "--offline"]);
        assert!(lock.output().unwrap().status.success());
        let ok = Bench { package: "demo", target: "ok" };
        let bad = Bench { package: "demo", target: "bad" };
        let broken = Bench { package: "demo", target: "broken" };
        let out = root.join("results");
        let options = Options { quick: true, ..Options::default() };
        let result = run_set(&root, &options, &[ok, broken, bad], &out, || {
            let mut c = runner::cargo(&root);
            c.env("CARGO_TARGET_DIR", root.join("target")).env_remove("CARGO_BUILD_BUILD_DIR");
            c
        });
        let ok_output = std::fs::read_to_string(out.join("demo.ok.txt")).unwrap_or_default();
        let bad_output = std::fs::read_to_string(out.join("demo.bad.txt")).unwrap_or_default();
        let report: Value = serde_json::from_str(&std::fs::read_to_string(out.join("report.json")).unwrap_or_default()).unwrap_or_default();
        std::fs::remove_dir_all(&root).unwrap();
        let err = result.unwrap_err();
        assert!(err.contains("2 of 3") && err.contains("demo/broken, demo/bad"), "{err}");
        assert!(ok_output.contains("args:") && ok_output.contains("--quick"), "{ok_output}");
        assert!(bad_output.contains("--quick"), "{bad_output}");
        assert_eq!(report["set"], "end-to-end");
        let statuses: Vec<&Value> = (0..3).map(|i| &report["benchmarks"][i]["status"]).collect();
        assert_eq!(statuses, ["passed", "failed", "failed"]);
        assert_eq!(report["benchmarks"][1]["output"], Value::Null);
        assert_eq!(report["benchmarks"][1]["seconds"], Value::Null);
        assert_eq!(report["benchmarks"][2]["output"], "demo.bad.txt");
        assert_eq!(report["benchmarks"].as_array().map(Vec::len), Some(3));
        assert!(report["commit"].get("sha").is_some() && report["host"]["os"] == std::env::consts::OS, "{report}");
    }

    #[test]
    fn an_empty_set_writes_a_report_with_no_benchmarks() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let out = std::env::temp_dir().join(format!("xtask-bench-empty-{}-{nanos}", std::process::id()));
        let options = Options { platform: true, ..Options::default() };
        let result = run_set(Path::new("."), &options, &[], &out, || Command::new("cargo"));
        let report: Value = serde_json::from_str(&std::fs::read_to_string(out.join("report.json")).unwrap_or_default()).unwrap_or_default();
        std::fs::remove_dir_all(&out).unwrap();
        result.unwrap();
        assert_eq!(report["set"], "platform");
        assert_eq!(report["benchmarks"], json!([]));
    }
}
