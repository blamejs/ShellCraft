//! Project checks, run as `cargo xtask <command>`.
//!
//! The steps run through `craft-xtask`'s runner, which runs them in order, stops at the first
//! failure and prints a summary. Each step also runs on its own, for example `cargo xtask clippy`.

mod bench;
mod egui_fork;
mod formats;
mod hotpath;
mod layers;
mod licenses;
mod release_ready;
mod scan;
mod secrets;
mod test_lint;
mod unsafe_code;
mod version;
mod wasm;
mod worker_runtime;
mod workspace;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use craft_xtask::runner::{self, RunOptions, Step, StepLog, TestMode};

/// This package, which the workspace test command leaves out (see [`test`]).
const XTASK_PACKAGE: &str = "xtask";

/// Optional features covered by workspace lint and tests without enabling them in the apps.
const CHECK_FEATURES: &str = "craft-journal/fs,shellcraft-model/palette-import";

/// The steps of `cargo xtask ci`, in the order they run.
const CI_STEPS: &[&str] = &[
    "fmt",
    "egui-fork",
    "clippy",
    "test",
    "test-lint",
    "layers",
    "unsafe",
    "assets",
    "brands",
    "secrets",
    "licenses",
    "formats",
    "hotpath",
    "docs",
    "wasm",
];

const CI_USAGE: &str = "usage: cargo xtask ci [--report <file>]";

const USAGE: &str = "\
usage: cargo xtask <command>

commands:
  fmt        cargo fmt --all -- --check
  egui-fork  every egui package in Cargo.lock comes from the egui fork that the pinned craft-libs rev
             is built with (craft::egui_fork), craft-libs and winit packages come from their pinned
             revs, and Cargo.lock holds one version of the windows crate at most
  clippy     cargo clippy --workspace --all-targets --features craft-journal/fs -- -D warnings
  test       the workspace tests with craft-journal/fs, then the tests of this xtask package
  test-lint  tests that a wrong result can pass, in the lines changed since a base (xtask/src/test_lint.rs);
             `test-lint --base <rev>` sets the base, `test-lint --all` lists every hit and does not fail
  layers     the crate layers, the apps' banned dependencies and the manifest rules (AGENTS.md)
  unsafe     `unsafe` code only in the modules AGENTS.md lists, and the lints that forbid it elsewhere
  assets     every asset file has a row in ASSETS.md (AGENTS.md)
  brands     user-visible text names no other terminal app (AGENTS.md)
  secrets    no file Git tracks or would add holds a token shape (AGENTS.md)
  licenses   deny.toml and the Worker npm lockfile against the Craft license rules, then cargo deny
             --locked check advisories bans licenses sources (needs cargo-deny and the network)
  formats    the format registry, the fixtures of each format version and the format tags in the
             sources (AGENTS.md)
  hotpath    explicit Mutex or RwLock names in the declared hot-path modules, with allocation advisories
  docs       the command and MCP documentation match the engine's command registry
  wasm       cargo check --target wasm32-unknown-unknown for the crates that build for the web
  ci         fmt, egui-fork, clippy, test, test-lint, layers, unsafe, assets, brands, secrets,
             licenses, formats, hotpath, docs and wasm in that order, stopping at the first failure
             (wasm is left out while no crate builds for the web);
             `ci --report <file>` also writes the result of each step to <file> as JSON
  version    print the workspace version; `version set <version>` changes it and Cargo.lock
  release-ready
             count the pull requests merged into main since the previous alpha tag, or since the
             root commit while there is none; exits 0 at 50 or more after the first alpha, 1 when
             not ready and 2 on an error
  worker-runtime
             build the vault Worker with its test routes, run it in the local Workers runtime
             (workerd, installed by npm ci) and drive its routes; needs Node.js 22.12 or later and
             worker-build 0.9.0. With --release-smoke, check the already-built release modules
             in the already-installed workerd and run a local smoke check.
  worker-modules
             the vault Worker's modules in its build/ folder exist and were built without the test
             routes; wrangler.toml's build command runs it after worker-build
  bench      the end-to-end benchmarks, or with `--platform` this operating system's own
             benchmarks; `--quick` makes a short run, and the report goes to bench/ in the
             target folder (`bench --help` lists the options)

The clippy and test steps also enable the shellcraft-model/palette-import fixture suite.
";

fn main() -> ExitCode {
    // Arguments are read as `OsString`, so a report path that is not UTF-8 is accepted.
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let rest = args.get(1..).unwrap_or(&[]);
    let help = matches!(rest, [flag] if flag == "--help" || flag == "-h");
    let result = match args.first().map(|a| a.to_str()) {
        Some(Some("ci")) if help => {
            println!("{CI_USAGE}");
            Ok(())
        }
        Some(Some("test-lint")) if help => {
            println!("usage: cargo xtask test-lint [--all | --base <rev>]");
            Ok(())
        }
        Some(Some("ci")) => root().and_then(|root| ci(&root, rest)),
        Some(Some("test-lint")) if !rest.is_empty() => text_args(rest).and_then(|rest| {
            let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
            root().and_then(|root| test_lint::run(&root, &rest))
        }),
        Some(Some(name)) if CI_STEPS.contains(&name) => root().and_then(|root| single(&root, name, rest)),
        Some(Some("version")) => version::run_command(rest),
        Some(Some("worker-runtime")) if help => {
            println!("{WORKER_RUNTIME_USAGE}");
            Ok(())
        }
        Some(Some("worker-modules")) if help => {
            println!("Usage: cargo xtask worker-modules");
            Ok(())
        }
        Some(Some("worker-runtime")) => root().and_then(|root| worker_runtime(&root, rest)),
        Some(Some("worker-modules")) => root().and_then(|root| worker_modules(&root, rest)),
        Some(Some("release-ready")) => return release_ready::main(rest),
        Some(Some("bench")) => bench::run(root, rest),
        Some(Some("-h" | "--help" | "help")) | None => {
            print!("{USAGE}");
            Ok(())
        }
        Some(_) => Err(format!("unknown command `{}`\n\n{USAGE}", args.first().map(|a| a.to_string_lossy()).unwrap_or_default())),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The workspace root: the parent of this package's manifest directory.
fn root() -> Result<PathBuf, String> {
    runner::root(Path::new(env!("CARGO_MANIFEST_DIR"))).map_err(String::from)
}

/// `args` as text, or an error naming the first argument that is not UTF-8.
fn text_args(args: &[OsString]) -> Result<Vec<String>, String> {
    args.iter().map(|a| a.to_str().map(str::to_owned).ok_or_else(|| format!("`{}` is not valid UTF-8", a.to_string_lossy()))).collect()
}

/// `cargo xtask ci [--report <file>]`.
///
/// The `wasm` step is left out while no crate builds for the web, so that the summary and the
/// report never count a check that did not run as passed.
fn ci(root: &Path, args: &[OsString]) -> Result<(), String> {
    let options = match args {
        [] => RunOptions::default(),
        [flag, path] if flag == "--report" => RunOptions::default().with_report(path),
        _ => return Err(format!("{CI_USAGE}\n\n{USAGE}")),
    };
    let names = ci_steps(wasm::crates());
    if names.len() < CI_STEPS.len() {
        eprintln!("note: the wasm step is left out because no crate in the workspace builds for {} yet", wasm::TARGET);
    }
    let mut steps: Vec<Step<'_>> = names.iter().filter_map(|name| step(root, name)).collect();
    runner::run_steps(&mut steps, &options).map(|_| ()).map_err(String::from)
}

/// One step of `ci` run on its own. The `wasm` step with no crate to check is an error, so a script
/// that runs it never reads the skipped check as passed.
fn single(root: &Path, name: &str, args: &[OsString]) -> Result<(), String> {
    if !args.is_empty() {
        return Err(format!("`cargo xtask {name}` takes no arguments\n\n{USAGE}"));
    }
    if name == "wasm" {
        wasm_has_crates(wasm::crates())?;
    }
    let mut steps: Vec<Step<'_>> = step(root, name).into_iter().collect();
    runner::run_steps(&mut steps, &RunOptions::default().with_title(name)).map(|_| ()).map_err(String::from)
}

const WORKER_RUNTIME_USAGE: &str = "Usage: cargo xtask worker-runtime [--release-smoke]";

/// `cargo xtask worker-runtime` ([`worker_runtime`]).
fn worker_runtime(root: &Path, args: &[OsString]) -> Result<(), String> {
    let release_smoke = match args {
        [] => false,
        [flag] if flag == "--release-smoke" => true,
        _ => return Err(format!("{WORKER_RUNTIME_USAGE}\n\n{USAGE}")),
    };
    let mut steps = [Step::new("worker-runtime", move |log| worker_runtime::run(root, release_smoke, log))];
    runner::run_steps(&mut steps, &RunOptions::default().with_title("worker-runtime")).map(|_| ()).map_err(String::from)
}

/// `cargo xtask worker-modules` ([`worker_runtime::check_release_modules`]).
fn worker_modules(root: &Path, args: &[OsString]) -> Result<(), String> {
    if !args.is_empty() {
        return Err(format!("`cargo xtask worker-modules` takes no arguments\n\n{USAGE}"));
    }
    worker_runtime::check_release_modules(root)
}

/// The steps of `ci` when the `wasm` step checks `wasm_crates`: every step in [`CI_STEPS`], without
/// `wasm` when `wasm_crates` is empty.
fn ci_steps(wasm_crates: &[&str]) -> Vec<&'static str> {
    CI_STEPS.iter().copied().filter(|name| *name != "wasm" || !wasm_crates.is_empty()).collect()
}

/// An error when the `wasm` step has no crate to check in `wasm_crates`.
fn wasm_has_crates(wasm_crates: &[&str]) -> Result<(), String> {
    if wasm_crates.is_empty() {
        return Err(format!("wasm: not run, because no crate in the workspace builds for {} yet", wasm::TARGET));
    }
    Ok(())
}

/// The step called `name`, or `None` for a name that is not a step.
fn step<'a>(root: &'a Path, name: &str) -> Option<Step<'a>> {
    let step = match name {
        "fmt" => Step::new("fmt", move |log| fmt(root, log)),
        "egui-fork" => Step::new("egui-fork", move |log| egui_fork::run(root, log)),
        "clippy" => Step::new("clippy", move |log| clippy(root, log)),
        "test" => Step::new("test", move |log| test(root, log)),
        "test-lint" => Step::new("test-lint", move |log| {
            log.command("cargo xtask test-lint");
            test_lint::run(root, &[])
        }),
        "layers" => Step::new("layers", move |log| layers::run(root, log)),
        "unsafe" => Step::new("unsafe", move |log| unsafe_code::run(root, log)),
        "assets" => Step::new("assets", move |log| scan::assets(root, log)),
        "brands" => Step::new("brands", move |log| scan::brands(root, log)),
        "secrets" => Step::new("secrets", move |log| secrets::run(root, log)),
        "licenses" => Step::new("licenses", move |log| licenses::run(root, log)),
        "formats" => Step::new("formats", move |log| formats::run(root, log)),
        "hotpath" => Step::new("hotpath", move |log| hotpath::run(root, log)),
        "docs" => Step::new("docs", move |log| check_command_docs(root, log)),
        "wasm" => Step::new("wasm", move |log| wasm::run(root, log, wasm::crates())),
        _ => return None,
    };
    Some(step)
}

fn check_command_docs(root: &Path, log: &mut StepLog) -> Result<(), String> {
    log.command("verify generated ShellCraft command documentation");
    for (name, expected) in shellcraft_engine::docs::pages() {
        let path = root.join("docs").join(name);
        let page = std::fs::read_to_string(&path).map_err(|error| format!("Could not read {}: {error}", path.display()))?;
        if page.replace("\r\n", "\n") != expected {
            return Err(format!("docs/{name} is out of date. Run `cargo run -p shellcraft-cli -- app docs` from the workspace root."));
        }
    }
    Ok(())
}

fn fmt(root: &Path, log: &mut StepLog) -> Result<(), String> {
    let mut c = runner::cargo(root);
    c.args(["fmt", "--all", "--", "--check"]);
    runner::run(c, log.command("cargo fmt --all -- --check"))
}

fn clippy(root: &Path, log: &mut StepLog) -> Result<(), String> {
    let mut c = runner::cargo(root);
    c.args(["clippy", "--workspace", "--all-targets", "--features", CHECK_FEATURES, "--", "-D", "warnings"]);
    runner::run(c, log.command(&format!("cargo clippy --workspace --all-targets --features {CHECK_FEATURES} -- -D warnings")))
}

/// The workspace tests without this package, then this package's own unit tests.
///
/// The workspace command leaves this package out, so that the test build does not replace the
/// `xtask` executable that is running it, which Windows does not allow. It runs only when the
/// workspace has another member, because Cargo fails on a selection with no package in it. The unit
/// tests build into a test executable of their own, so the second command does not replace the
/// running one either.
fn test(root: &Path, log: &mut StepLog) -> Result<(), String> {
    let (workspace, label) =
        runner::nextest_or_test(root, XTASK_PACKAGE, TestMode::CargoTest, &["--features", CHECK_FEATURES]).map_err(String::from)?;
    let own_label = format!("cargo test --package {XTASK_PACKAGE} --bins");
    if workspace::members(root)?.iter().any(|name| name != XTASK_PACKAGE) {
        log.command(&format!("{label} && {own_label}"));
        runner::run(workspace, &label)?;
    } else {
        log.command(&own_label);
        println!("test: the workspace has no member besides {XTASK_PACKAGE}, so `{label}` did not run");
    }
    let mut own = runner::cargo(root);
    own.args(["test", "--package", XTASK_PACKAGE, "--bins"]);
    runner::run(own, &own_label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wasm_step_with_no_crate_to_check_is_an_error() {
        let err = wasm_has_crates(&[]).unwrap_err();
        assert!(err.contains("not run"), "{err}");
        assert_eq!(wasm_has_crates(&["shellcraft-formats"]), Ok(()));
    }

    #[test]
    fn ci_leaves_the_wasm_step_out_only_with_no_crate_to_check() {
        assert_eq!(
            ci_steps(&[]),
            [
                "fmt",
                "egui-fork",
                "clippy",
                "test",
                "test-lint",
                "layers",
                "unsafe",
                "assets",
                "brands",
                "secrets",
                "licenses",
                "formats",
                "hotpath",
                "docs"
            ]
        );
        assert_eq!(ci_steps(&["shellcraft-formats"]), CI_STEPS);
    }
}
