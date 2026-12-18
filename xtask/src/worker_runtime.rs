//! `cargo xtask worker-runtime`: runs the vault Worker in the local Workers runtime and drives its
//! routes end to end.
//!
//! The command runs these steps in `apps/shellcraft-vault-worker` and stops at the first failure:
//!
//! 1. `npm ci --ignore-scripts`, which installs `workerd`, the local Workers runtime, at the
//!    version and with the hashes that `package-lock.json` pins, without running package scripts.
//!    The command runs the runtime's binary from its platform package directly.
//! 2. `worker-build --release . --features runtime-testing`, which builds the Worker with the routes
//!    that create vaults (`src/testing.rs`) into `build/`.
//! 3. Writes the runtime's configuration to a new folder in the system's temporary folder, from
//!    `wrangler.toml`'s name, entry module (`main`), compatibility date, variables, Durable Object
//!    bindings and SQLite migrations, with the Worker's modules and a storage folder next to it.
//! 4. Runs the `worker_runtime` example with the runtime, the configuration and the storage folder.
//!    The example starts the runtime, drives the routes, stops the runtime and checks what each
//!    Durable Object left in its SQLite file.
//!
//! It needs Node.js 22.12 or later with `npm`, and `worker-build` 0.9.0
//! (`cargo install --locked worker-build@0.9.0`) on `PATH`. The temporary folder is removed when the
//! example ends.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use craft_xtask::runner::{self, StepLog};
use toml_edit::{Document, Item};

/// The Worker's folder, from the workspace root.
const APP: &str = "apps/shellcraft-vault-worker";

/// The package of the Worker and of the example that drives it.
const PACKAGE: &str = "shellcraft-vault-worker";

/// The feature that adds the test routes.
const FEATURE: &str = "runtime-testing";

/// The folder `worker-build` writes the Worker to, as `wrangler.toml`'s `main` names it.
const BUILD: &str = "build/";

/// The modules in [`BUILD`] that the entry module imports, with their kinds: the JavaScript glue and
/// the Wasm module.
const IMPORTED: [(&str, &str); 2] = [("index.js", "esModule"), ("index_bg.wasm", "wasm")];

/// Runs the steps.
pub fn run(root: &Path, log: &mut StepLog) -> Result<(), String> {
    let app = root.join(APP);
    let mut npm = Command::new(if cfg!(windows) { "npm.cmd" } else { "npm" });
    npm.current_dir(&app).args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"]);
    runner::run(npm, log.command("npm ci --ignore-scripts --no-audit --no-fund"))
        .map_err(|e| format!("{e} (it needs Node.js 22.12 or later with npm)"))?;

    let mut build = Command::new("worker-build");
    build.current_dir(&app).args(["--release", ".", "--features", FEATURE]);
    let label = format!("worker-build --release . --features {FEATURE}");
    runner::run(build, log.command(&label)).map_err(|e| format!("{e} (install it with `cargo install --locked worker-build@0.9.0`)"))?;

    let workerd = app.join("node_modules").join("@cloudflare").join(format!("workerd-{}", platform()?)).join("bin").join(executable("workerd"));
    let dir = std::env::temp_dir().join(format!("{PACKAGE}-runtime-{}", std::process::id()));
    let result = prepare(&app, &dir).and_then(|(config, storage)| {
        let mut example = runner::cargo(root);
        example.args(["run", "--locked", "--package", PACKAGE, "--example", "worker_runtime", "--"]).arg(&workerd).arg(&config).arg(&storage);
        runner::run(
            example,
            log.command(&format!("cargo run --locked --package {PACKAGE} --example worker_runtime -- <workerd> <configuration> <storage>")),
        )
    });
    let removed = std::fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()));
    result.and(removed)
}

/// Makes `dir` with the Worker's modules, an empty `storage` folder and `config.capnp`, and returns
/// the configuration's and the storage folder's paths.
fn prepare(app: &Path, dir: &Path) -> Result<(PathBuf, PathBuf), String> {
    let storage = dir.join("storage");
    if dir.exists() {
        std::fs::remove_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::create_dir_all(&storage).map_err(|e| format!("{}: {e}", storage.display()))?;
    let wrangler_path = app.join("wrangler.toml");
    let wrangler = std::fs::read_to_string(&wrangler_path).map_err(|e| format!("{}: {e}", wrangler_path.display()))?;
    let storage_text = storage.to_str().ok_or_else(|| format!("{} is not valid UTF-8", storage.display()))?;
    let runtime = config_from(&wrangler, storage_text)?;
    for module in &runtime.modules {
        let (from, to) = (app.join(BUILD).join(module), dir.join(module));
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        std::fs::copy(&from, &to).map_err(|e| format!("{}: {e}", from.display()))?;
    }
    let config = dir.join("config.capnp");
    std::fs::write(&config, runtime.text).map_err(|e| format!("{}: {e}", config.display()))?;
    Ok((config, storage))
}

/// The suffix of the `@cloudflare/workerd-*` package for this machine.
fn platform() -> Result<&'static str, String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok("linux-64"),
        ("linux", "aarch64") => Ok("linux-arm64"),
        ("macos", "x86_64") => Ok("darwin-64"),
        ("macos", "aarch64") => Ok("darwin-arm64"),
        ("windows", "x86_64") => Ok("windows-64"),
        (os, arch) => Err(format!("the local Workers runtime has no build for {os} on {arch}")),
    }
}

/// `name` with this platform's executable extension.
fn executable(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// The runtime's configuration and the Worker modules it loads.
#[derive(Debug)]
pub struct RuntimeConfig {
    /// The configuration, which names each module by its path in [`BUILD`] and loads it from the
    /// same path next to the configuration file.
    pub text: String,
    /// The modules' paths in [`BUILD`], the entry module first.
    pub modules: Vec<String>,
}

/// The runtime's configuration for the Worker that `wrangler` (the text of `wrangler.toml`)
/// describes, with its Durable Objects' storage in the folder `storage`.
///
/// The Worker's entry module is `wrangler.toml`'s `main`, which must be in [`BUILD`], followed by
/// the modules it imports ([`IMPORTED`]). It gets the compatibility date, each of `[vars]` as a text
/// binding, and each `[[durable_objects.bindings]]` entry as a Durable Object namespace binding.
/// Every bound class must be created by a `[[migrations]]` entry's `new_sqlite_classes`, and its
/// namespace has SQLite storage. The runtime listens on `127.0.0.1` on a port the system picks.
pub fn config_from(wrangler: &str, storage: &str) -> Result<RuntimeConfig, String> {
    let doc = Document::parse(wrangler).map_err(|e| format!("wrangler.toml is not valid TOML: {e}"))?;
    let text = |key: &str| doc.get(key).and_then(Item::as_str).ok_or_else(|| format!("wrangler.toml has no `{key}` string"));
    let name = text("name")?;
    let date = text("compatibility_date")?;
    let main = text("main")?;
    let entry = main.strip_prefix(BUILD).filter(|m| !m.is_empty()).ok_or_else(|| format!("wrangler.toml's `main` ({main}) is not in {BUILD}"))?;
    let mut modules = vec![(entry, "esModule")];
    modules.extend(IMPORTED.iter().copied().filter(|(module, _)| *module != entry));

    let mut sqlite_classes = BTreeSet::new();
    if let Some(migrations) = doc.get("migrations") {
        let migrations = migrations.as_array_of_tables().ok_or("wrangler.toml's `migrations` is not a list of tables")?;
        for migration in migrations {
            if let Some(classes) = migration.get("new_sqlite_classes") {
                let classes = classes.as_array().ok_or("a migration's `new_sqlite_classes` is not a list")?;
                for class in classes {
                    sqlite_classes.insert(class.as_str().ok_or("a migration's `new_sqlite_classes` holds a value that is not a string")?);
                }
            }
        }
    }

    let mut bindings = Vec::new();
    if let Some(vars) = doc.get("vars") {
        let vars = vars.as_table_like().ok_or("wrangler.toml's `vars` is not a table")?;
        for (key, value) in vars.iter() {
            let value = value.as_str().ok_or_else(|| format!("the variable `{key}` is not a string"))?;
            bindings.push(format!("(name = {}, text = {})", quote(key), quote(value)));
        }
    }
    let mut namespaces = BTreeSet::new();
    if let Some(objects) = doc.get("durable_objects").and_then(|d| d.get("bindings")) {
        let objects = objects.as_array_of_tables().ok_or("wrangler.toml's `durable_objects.bindings` is not a list of tables")?;
        for object in objects {
            let field = |key: &str| object.get(key).and_then(Item::as_str).ok_or_else(|| format!("a Durable Object binding has no `{key}` string"));
            let (binding, class) = (field("name")?, field("class_name")?);
            if !sqlite_classes.contains(class) {
                return Err(format!("the class `{class}` of the binding `{binding}` is not created by a migration's `new_sqlite_classes`"));
            }
            bindings.push(format!("(name = {}, durableObjectNamespace = {})", quote(binding), quote(class)));
            namespaces.insert(class);
        }
    }

    let mut out = String::from("using Workerd = import \"/workerd/workerd.capnp\";\n\n");
    out.push_str("const config :Workerd.Config = (\n  services = [\n    (name = \"main\", worker = .worker),\n");
    let _ = writeln!(out, "    (name = \"storage\", disk = (path = {}, writable = true)),", quote(storage));
    out.push_str("  ],\n  sockets = [(name = \"http\", address = \"127.0.0.1:0\", http = (), service = \"main\")],\n);\n\n");
    out.push_str("const worker :Workerd.Worker = (\n  modules = [\n");
    for (module, kind) in &modules {
        let _ = writeln!(out, "    (name = {0}, {kind} = embed {0}),", quote(module));
    }
    let _ = writeln!(out, "  ],\n  compatibilityDate = {},\n  bindings = [", quote(date));
    for binding in &bindings {
        let _ = writeln!(out, "    {binding},");
    }
    out.push_str("  ],\n  durableObjectNamespaces = [\n");
    for class in &namespaces {
        let _ = writeln!(out, "    (className = {}, uniqueKey = {}, enableSql = true),", quote(class), quote(&format!("{name}-{class}")));
    }
    out.push_str("  ],\n  durableObjectStorage = (localDisk = \"storage\"),\n);\n");
    Ok(RuntimeConfig { text: out, modules: modules.into_iter().map(|(module, _)| module.to_owned()).collect() })
}

/// `value` as a Cap'n Proto text literal.
fn quote(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => {
                let mut buf = [0; 4];
                for byte in c.encode_utf8(&mut buf).bytes() {
                    let _ = write!(out, "\\x{byte:02x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const WRANGLER: &str = r#"
name = "vault"
main = "build/worker/shim.mjs"
compatibility_date = "2026-12-01"

[vars]
VAULT_HOST = "localhost:8787"

[[durable_objects.bindings]]
name = "VAULTS"
class_name = "VaultObject"

[[migrations]]
tag = "v1"
new_sqlite_classes = ["VaultObject"]
"#;

    #[test]
    fn the_configuration_binds_each_variable_and_object_namespace_with_sqlite_storage() {
        let RuntimeConfig { text: config, modules } = config_from(WRANGLER, "C:\\tmp\\storage").unwrap();
        assert_eq!(modules, ["worker/shim.mjs", "index.js", "index_bg.wasm"]);
        assert!(config.contains(r#"(name = "worker/shim.mjs", esModule = embed "worker/shim.mjs")"#), "{config}");
        assert!(config.contains(r#"(name = "VAULT_HOST", text = "localhost:8787")"#), "{config}");
        assert!(config.contains(r#"(name = "VAULTS", durableObjectNamespace = "VaultObject")"#), "{config}");
        assert!(config.contains(r#"(className = "VaultObject", uniqueKey = "vault-VaultObject", enableSql = true)"#), "{config}");
        assert!(config.contains(r#"compatibilityDate = "2026-12-01""#), "{config}");
        assert!(config.contains(r#"path = "C:\\tmp\\storage""#), "{config}");
    }

    #[test]
    fn a_bound_class_without_a_sqlite_migration_is_refused() {
        let wrangler = WRANGLER.replace("new_sqlite_classes", "new_classes");
        let err = config_from(&wrangler, "storage").unwrap_err();
        assert!(err.contains("VaultObject"), "{err}");
    }
}
