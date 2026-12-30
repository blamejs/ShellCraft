//! `cargo xtask licenses`: every dependency's license is on the Craft allowlist and every dependency
//! comes from an allowed source, checked by `cargo deny` with the root `deny.toml`.
//!
//! The step first checks `deny.toml` itself:
//!
//! - `[graph]` covers the whole workspace: `all-features` is `true`, and `targets`, `exclude`,
//!   `exclude-dev` and `exclude-unpublished` leave nothing out. `targets`, `exclude`,
//!   `all-features` and `exclude-dev` are not set at the top level, where cargo-deny still reads
//!   them and lets them replace the ones in `[graph]`.
//! - `[licenses] allow` names exactly the identifiers on [`CRAFT_ALLOWLIST`], the list in
//!   storytold/craft-contrib `standards/licences.md`, and `confidence-threshold` is at least
//!   [`MIN_CONFIDENCE`]. `[licenses] clarify` is empty. `[licenses] include-dev` is `true` and
//!   `include-build` is absent or `true`, so dev-only and build-only dependencies are checked.
//!   `[licenses.private] ignore` is absent or `false`, and `[licenses.private]` widens nothing
//!   with `ignore-sources` or `registries`.
//! - MPL-2.0 appears only in a `[licenses] exceptions` entry that names one third-party crate, and an
//!   exception allows nothing else that is not on the allowlist.
//! - `[sources]` denies unknown registries and Git repositories, allows only crates.io and the
//!   storytold organization on GitHub, and requires every Git dependency to name a `rev`.
//! - `[bans] wildcards` is `"deny"`.
//! - `[advisories] yanked` is `"deny"`, `unmaintained` and `unsound` are `"all"`, every `ignore` entry
//!   names one advisory with `id` and gives a `reason`, and no other setting narrows the check.
//!
//! The step fails when a supplemental exceptions file that cargo-deny would merge into `deny.toml`
//! exists ([`supplemental_exceptions`]), when a dependency comes from a path and is not a
//! workspace member ([`path_dependencies`]), because cargo-deny's `sources` check skips packages
//! without a source, and when a crate with an MPL-2.0 exception does not come from crates.io
//! ([`exceptions_not_from_crates_io`]). It then runs
//! `cargo deny --locked check advisories bans licenses sources` over the whole workspace. The
//! advisories check fetches the RustSec advisory database. The step fails when `cargo-deny` is not
//! installed or does not run.
//! It also checks the Worker's exact `workerd` pin, the matching top-level runtime and platform
//! records in its npm lockfile, and the SPDX licenses of all nonroot package records.

use std::path::Path;

use craft_xtask::runner::{self, StepLog};
use spdx::{AdditionItem, Expression, LicenseItem, LicenseReq, Licensee};
use toml_edit::{Document, Item, TableLike, Value};

use crate::worker_runtime::WORKERD_PLATFORMS;
use crate::workspace;

/// The license identifiers of storytold/craft-contrib `standards/licences.md`, "The allowlist".
pub const CRAFT_ALLOWLIST: &[&str] = &[
    "ISC",
    "MIT",
    "MIT-0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "Apache-2.0",
    "Apache-2.0 WITH LLVM-exception",
    "Unicode-3.0",
    "Unicode-DFS-2016",
    "Zlib",
    "BSL-1.0",
    "0BSD",
    "Unlicense",
    "IJG",
    "NCSA",
    "CDLA-Permissive-2.0",
    "CC0-1.0",
    "CC-BY-4.0",
    "CC-BY-SA-4.0",
    "OFL-1.1",
    "Ubuntu-font-1.0",
    "Bitstream-Vera",
    "LicenseRef-Public-Domain",
];

/// The licenses that `standards/licences.md` allows only for third-party crates used unmodified
/// (`MPL-2.0+` counts as `MPL-2.0`). `deny.toml` accepts them only for the crates it names in
/// `[licenses] exceptions`.
pub const BY_NAME_ONLY: &[&str] = &["MPL-2.0", "MPL-2.0+"];

/// The lowest `[licenses] confidence-threshold` the step accepts.
pub const MIN_CONFIDENCE: f64 = 0.93;

/// The one registry `[sources] allow-registry` names.
const CRATES_IO: &str = "https://github.com/rust-lang/crates.io-index";

/// The one GitHub organization `[sources] allow-org` names.
const GIT_ORG: &str = "storytold";

/// The `cargo` arguments the step runs.
const DENY_ARGS: &[&str] = &["deny", "--locked", "check", "advisories", "bans", "licenses", "sources"];
const WORKER_NPM_LOCK: &str = "apps/shellcraft-vault-worker/package-lock.json";
const WORKER_NPM_MANIFEST: &str = "apps/shellcraft-vault-worker/package.json";

pub fn run(root: &Path, log: &mut StepLog) -> Result<(), String> {
    let path = root.join("deny.toml");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let problems = check_config(&text)?;
    if !problems.is_empty() {
        return Err(format!("licenses: deny.toml has {} problems:\n  {}", problems.len(), problems.join("\n  ")));
    }
    let lock_path = root.join(WORKER_NPM_LOCK);
    let lock = std::fs::read_to_string(&lock_path).map_err(|e| format!("read {}: {e}", lock_path.display()))?;
    let manifest_path = root.join(WORKER_NPM_MANIFEST);
    let manifest = std::fs::read_to_string(&manifest_path).map_err(|e| format!("read {}: {e}", manifest_path.display()))?;
    check_worker_npm_licenses(&lock, &manifest).map_err(|e| format!("licenses: {WORKER_NPM_LOCK}: {e}"))?;
    let extra = supplemental_exceptions(root);
    if !extra.is_empty() {
        let list: Vec<String> = extra.iter().map(|p| p.display().to_string()).collect();
        return Err(format!(
            "licenses: cargo-deny would add the exceptions in these files to deny.toml's; remove them and put exceptions in deny.toml:\n  {}",
            list.join("\n  ")
        ));
    }
    let metadata = workspace::resolved_metadata(root)?;
    let paths = path_dependencies(&metadata)?;
    if !paths.is_empty() {
        return Err(format!(
            "licenses: these dependencies come from a path and are not workspace members; dependencies come only from crates.io and storytold Git repositories:\n  {}",
            paths.join("\n  ")
        ));
    }
    let altered = exceptions_not_from_crates_io(&text, &metadata)?;
    if !altered.is_empty() {
        return Err(format!(
            "licenses: MPL-2.0 is allowed only for crates used unmodified, and these crates with an MPL-2.0 exception do not come from crates.io:\n  {}",
            altered.join("\n  ")
        ));
    }
    deny_runs(root)?;
    let mut c = runner::cargo(root);
    c.args(DENY_ARGS);
    let label = format!("cargo {}", DENY_ARGS.join(" "));
    runner::run(c, log.command(&label))
}

/// Check the runtime pin and licenses of all nonroot records, including packages for other platforms.
fn check_worker_npm_licenses(lock: &str, manifest: &str) -> Result<(), String> {
    let lock: serde_json::Value = serde_json::from_str(lock).map_err(|e| format!("invalid JSON: {e}"))?;
    if lock.get("lockfileVersion").and_then(serde_json::Value::as_u64) != Some(3) {
        return Err("expected npm lockfile version 3".into());
    }
    let packages = lock.get("packages").and_then(serde_json::Value::as_object).ok_or("missing `packages` object")?;
    if !packages.get("").is_some_and(serde_json::Value::is_object) {
        return Err("missing root package record".into());
    }
    let manifest: serde_json::Value = serde_json::from_str(manifest).map_err(|e| format!("invalid {WORKER_NPM_MANIFEST}: {e}"))?;
    let pin = manifest["devDependencies"]["workerd"]
        .as_str()
        .filter(|pin| semver::Version::parse(pin).is_ok())
        .ok_or_else(|| format!("{WORKER_NPM_MANIFEST}: `devDependencies.workerd` must be a nonempty exact version"))?;
    let allowed: Vec<_> = CRAFT_ALLOWLIST
        .iter()
        .map(|id| Licensee::parse(id).map_err(|e| format!("invalid Craft allowlist entry {id:?}: {e}")))
        .collect::<Result<_, _>>()?;
    let mut problems = Vec::new();
    let platform_paths = WORKERD_PLATFORMS.iter().map(|&(_, _, suffix)| format!("node_modules/@cloudflare/workerd-{suffix}"));
    for location in std::iter::once("node_modules/workerd".to_owned()).chain(platform_paths) {
        match packages.get(&location) {
            Some(package) if package["version"].as_str() == Some(pin) => {}
            Some(_) => problems.push(format!("{location:?}: locked version must match the manifest pin {pin:?}")),
            None => problems.push(format!("{location:?}: missing top-level package record")),
        }
    }
    for (location, package) in packages {
        if location.is_empty() {
            continue;
        }
        let Some(declared) = package.get("license").and_then(serde_json::Value::as_str) else {
            problems.push(format!("{location:?}: missing SPDX license declaration"));
            continue;
        };
        match Expression::parse(declared) {
            Ok(expression) if expression.requirements().all(|term| !has_empty_spdx_reference(&term.req)) => {
                if !expression.evaluate(|term| allowed.iter().any(|license| license.satisfies(term))) {
                    problems.push(format!("{location:?}: license {declared:?} is outside the Craft allowlist"));
                }
            }
            _ => problems.push(format!("{location:?}: invalid SPDX license declaration {declared:?}")),
        }
    }
    if problems.is_empty() { Ok(()) } else { Err(problems.join("\n  ")) }
}

// spdx 0.13.8 can parse references with empty identifiers.
fn has_empty_spdx_reference(term: &LicenseReq) -> bool {
    matches!(&term.license, LicenseItem::Other(reference)
        if reference.lic_ref.is_empty() || reference.doc_ref.as_deref().is_some_and(str::is_empty))
        || matches!(&term.addition, Some(AdditionItem::Other(reference))
            if reference.add_ref.is_empty() || reference.doc_ref.as_deref().is_some_and(str::is_empty))
}

/// The supplemental exception files that cargo-deny reads next to `deny.toml`:
/// `deny.exceptions.toml`, `.deny.exceptions.toml` or `.cargo/deny.exceptions.toml` in `root` or
/// one of its ancestors.
pub fn supplemental_exceptions(root: &Path) -> Vec<std::path::PathBuf> {
    root.ancestors()
        .flat_map(|dir| ["deny.exceptions.toml", ".deny.exceptions.toml", ".cargo/deny.exceptions.toml"].map(|name| dir.join(name)))
        .filter(|path| path.exists())
        .collect()
}

/// The packages in resolved `cargo metadata` output that have no source and are not workspace
/// members, each as its name and manifest path. Cargo gives a path dependency no source.
pub fn path_dependencies(metadata: &[u8]) -> Result<Vec<String>, String> {
    let value: serde_json::Value = serde_json::from_slice(metadata).map_err(|e| format!("cargo metadata: {e}"))?;
    let list = |key: &str| value.get(key).and_then(serde_json::Value::as_array).ok_or_else(|| format!("cargo metadata: no `{key}` list"));
    let members = list("workspace_members")?;
    let mut found = Vec::new();
    for package in list("packages")? {
        let id = package.get("id").ok_or("cargo metadata: a package has no id")?;
        if package.get("source").is_some_and(|source| !source.is_null()) || members.contains(id) {
            continue;
        }
        let field = |key: &str| package.get(key).and_then(serde_json::Value::as_str).unwrap_or("?");
        found.push(format!("{} ({})", field("name"), field("manifest_path")));
    }
    Ok(found)
}

/// The packages in resolved `cargo metadata` output that have the name of a crate an MPL-2.0
/// exception in the text of `deny.toml` names and do not come from crates.io, each as its name,
/// version and source. An exception holds a name and versions but no source, so cargo-deny also
/// applies it to a changed copy of the crate in an allowed Git repository. A package counts at
/// every version, including one that the exception's own version requirement leaves out: another
/// version of an MPL-2.0 crate from a Git repository is a changed copy too.
pub fn exceptions_not_from_crates_io(deny_toml: &str, metadata: &[u8]) -> Result<Vec<String>, String> {
    let parsed = Document::parse(deny_toml).map_err(|e| format!("deny.toml is not valid TOML: {e}"))?;
    let entries: Vec<&dyn TableLike> = match at(parsed.as_item(), &["licenses", "exceptions"]) {
        Some(Item::Value(Value::Array(entries))) => entries.iter().filter_map(|entry| entry.as_inline_table().map(|t| t as &dyn TableLike)).collect(),
        Some(Item::ArrayOfTables(entries)) => entries.iter().map(|table| table as &dyn TableLike).collect(),
        _ => Vec::new(),
    };
    let names: Vec<&str> = entries
        .into_iter()
        .filter(|entry| strings(entry.get("allow")).is_some_and(|ids| ids.iter().any(|id| BY_NAME_ONLY.contains(id))))
        .filter_map(|entry| entry.get("crate").or_else(|| entry.get("name")).and_then(Item::as_str).map(crate_name))
        .collect();
    let value: serde_json::Value = serde_json::from_slice(metadata).map_err(|e| format!("cargo metadata: {e}"))?;
    let packages = value.get("packages").and_then(serde_json::Value::as_array).ok_or("cargo metadata: no `packages` list")?;
    let crates_io = format!("registry+{CRATES_IO}");
    let mut found = Vec::new();
    for package in packages {
        let field = |key: &str| package.get(key).and_then(serde_json::Value::as_str);
        let name = field("name").ok_or("cargo metadata: a package has no name")?;
        if names.contains(&name) && field("source") != Some(crates_io.as_str()) {
            found.push(format!("{name} {} ({})", field("version").unwrap_or("?"), field("source").unwrap_or("no source")));
        }
    }
    Ok(found)
}

/// Checks that `cargo deny --version` runs and exits successfully.
fn deny_runs(root: &Path) -> Result<(), String> {
    let mut c = runner::cargo(root);
    c.args(["deny", "--version"]);
    let out = c.output().map_err(|e| format!("licenses: could not run `cargo deny --version`: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.contains("no such command") {
        return Err("licenses: cargo-deny is not installed; install it with `cargo install cargo-deny --locked`".into());
    }
    Err(format!("licenses: `cargo deny --version` failed ({}): {}", out.status, stderr.trim()))
}

/// The problems in the text of a `deny.toml`, or an error when it is not valid TOML.
pub fn check_config(text: &str) -> Result<Vec<String>, String> {
    let parsed = Document::parse(text).map_err(|e| format!("deny.toml is not valid TOML: {e}"))?;
    let doc = parsed.as_item();
    let mut problems = Vec::new();
    check_graph(doc, &mut problems);
    check_licenses(doc, &mut problems);
    check_sources(doc, &mut problems);
    check_advisories(doc, &mut problems);
    if at(doc, &["bans", "wildcards"]).and_then(Item::as_str) != Some("deny") {
        problems.push("`[bans] wildcards` is not `\"deny\"`".to_owned());
    }
    Ok(problems)
}

/// The item at `path` from the document root `doc`, if there is one.
fn at<'a>(doc: &'a Item, path: &[&str]) -> Option<&'a Item> {
    path.iter().try_fold(doc, |item, key| item.get(key))
}

/// Whether `item` is absent or an empty list (an array or an array of tables).
fn empty_list(item: Option<&Item>) -> bool {
    match item {
        None => true,
        Some(Item::ArrayOfTables(tables)) => tables.is_empty(),
        Some(item) => item.as_array().is_some_and(|a| a.is_empty()),
    }
}

/// The strings of the list at `item`, or `None` when it is not a list of strings.
fn strings(item: Option<&Item>) -> Option<Vec<&str>> {
    item?.as_array()?.iter().map(Value::as_str).collect()
}

fn check_graph(doc: &Item, problems: &mut Vec<String>) {
    if at(doc, &["graph", "all-features"]).and_then(Item::as_bool) != Some(true) {
        problems.push("`[graph] all-features` is not `true`".to_owned());
    }
    for key in ["targets", "exclude"] {
        if !empty_list(at(doc, &["graph", key])) {
            problems.push(format!("`[graph] {key}` leaves crates out of the graph"));
        }
    }
    for key in ["exclude-dev", "exclude-unpublished"] {
        if at(doc, &["graph", key]).is_some_and(|v| v.as_bool() != Some(false)) {
            problems.push(format!("`[graph] {key}` leaves crates out of the graph"));
        }
    }
    for key in ["targets", "exclude", "all-features", "exclude-dev"] {
        if at(doc, &[key]).is_some() {
            problems.push(format!("`{key}` at the top level replaces `[graph] {key}`; remove it"));
        }
    }
}

fn check_licenses(doc: &Item, problems: &mut Vec<String>) {
    match at(doc, &["licenses", "allow"]).and_then(Item::as_array) {
        Some(allow) => {
            let mut named = Vec::new();
            for value in allow {
                match value.as_str() {
                    Some(id) if BY_NAME_ONLY.contains(&id) => {
                        problems.push(format!("`[licenses] allow` names {id}, which is accepted only for a crate named in `[licenses] exceptions`"))
                    }
                    Some(id) if !CRAFT_ALLOWLIST.contains(&id) => {
                        problems.push(format!("`[licenses] allow` names `{id}`, which is not on the Craft allowlist"))
                    }
                    Some(id) => named.push(id),
                    None => problems.push(format!("`[licenses] allow` holds `{}`, which is not a string", value.to_string().trim())),
                }
            }
            for id in CRAFT_ALLOWLIST.iter().filter(|id| !named.contains(id)) {
                problems.push(format!("`[licenses] allow` is missing `{id}`, which is on the Craft allowlist"));
            }
        }
        None => problems.push("`[licenses] allow` is missing or is not a list".to_owned()),
    }
    let threshold = at(doc, &["licenses", "confidence-threshold"]).and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)));
    if !threshold.is_some_and(|t| t >= MIN_CONFIDENCE) {
        problems.push(format!("`[licenses] confidence-threshold` is missing or below {MIN_CONFIDENCE}"));
    }
    if !empty_list(at(doc, &["licenses", "clarify"])) {
        problems.push("`[licenses] clarify` overrides the licenses cargo-deny finds; it must be empty".to_owned());
    }
    if at(doc, &["licenses", "include-dev"]).and_then(Item::as_bool) != Some(true) {
        problems.push("`[licenses] include-dev` is not `true`, so dev-only dependencies are not license-checked".to_owned());
    }
    if at(doc, &["licenses", "include-build"]).is_some_and(|v| v.as_bool() != Some(true)) {
        problems.push("`[licenses] include-build` is not `true`, so build-only dependencies are not license-checked".to_owned());
    }
    if at(doc, &["licenses", "private", "ignore"]).is_some_and(|v| v.as_bool() != Some(false)) {
        problems.push("`[licenses.private] ignore` is not `false`, so unpublished crates are not license-checked".to_owned());
    }
    for key in ["ignore-sources", "registries"] {
        if !empty_list(at(doc, &["licenses", "private", key])) {
            problems.push(format!("`[licenses.private] {key}` must be empty"));
        }
    }
    match at(doc, &["licenses", "exceptions"]) {
        None => {}
        Some(Item::Value(Value::Array(entries))) => {
            for (i, entry) in entries.iter().enumerate() {
                match entry.as_inline_table() {
                    Some(table) => check_exception(i, table.get("crate").or_else(|| table.get("name")), table.get("allow"), problems),
                    None => problems.push(format!("`[licenses] exceptions` entry {} is not a table", i + 1)),
                }
            }
        }
        Some(Item::ArrayOfTables(entries)) => {
            for (i, table) in entries.iter().enumerate() {
                let krate = table.get("crate").or_else(|| table.get("name")).and_then(Item::as_value);
                check_exception(i, krate, table.get("allow").and_then(Item::as_value), problems);
            }
        }
        Some(_) => problems.push("`[licenses] exceptions` is not a list of tables".to_owned()),
    }
}

/// The crate name in `spec` (`name`, `name@version` or `name:version`).
fn crate_name(spec: &str) -> &str {
    spec.split(['@', ':']).next().unwrap_or(spec)
}

/// Whether the crate `spec` names is one of the workspace's own crates (`xtask` and the
/// `shellcraft` crates) or a Craft crate (the `craft` facade and the `craft-` crates).
fn first_party(spec: &str) -> bool {
    let name = crate_name(spec);
    ["shellcraft", "xtask", "craft"].contains(&name) || name.starts_with("shellcraft-") || name.starts_with("craft-")
}

/// The problems in exception entry `i` (counted from 0), given its crate and `allow` values.
fn check_exception(i: usize, krate: Option<&Value>, allow: Option<&Value>, problems: &mut Vec<String>) {
    let n = i + 1;
    let name = match krate.and_then(Value::as_str) {
        Some(name) if !name.trim().is_empty() => name,
        _ => {
            problems.push(format!("`[licenses] exceptions` entry {n} names no crate"));
            "?"
        }
    };
    if first_party(name) {
        problems.push(format!("`[licenses] exceptions` entry {n} names `{name}`, which is not a third-party crate"));
    }
    let ids = match allow.and_then(Value::as_array) {
        Some(ids) if !ids.is_empty() => ids,
        _ => {
            problems.push(format!("`[licenses] exceptions` entry {n} ({name}) allows no license"));
            return;
        }
    };
    for value in ids {
        match value.as_str() {
            Some(id) if BY_NAME_ONLY.contains(&id) || CRAFT_ALLOWLIST.contains(&id) => {}
            Some(id) => problems.push(format!("`[licenses] exceptions` entry {n} ({name}) allows `{id}`, which is not on the Craft allowlist")),
            None => problems.push(format!("`[licenses] exceptions` entry {n} ({name}) holds `{}`, which is not a string", value.to_string().trim())),
        }
    }
}

fn check_sources(doc: &Item, problems: &mut Vec<String>) {
    for key in ["unknown-registry", "unknown-git"] {
        if at(doc, &["sources", key]).and_then(Item::as_str) != Some("deny") {
            problems.push(format!("`[sources] {key}` is not `\"deny\"`"));
        }
    }
    if at(doc, &["sources", "required-git-spec"]).and_then(Item::as_str) != Some("rev") {
        problems.push("`[sources] required-git-spec` is not `\"rev\"`".to_owned());
    }
    if strings(at(doc, &["sources", "allow-registry"])) != Some(vec![CRATES_IO]) {
        problems.push(format!("`[sources] allow-registry` is not `[\"{CRATES_IO}\"]`"));
    }
    if !empty_list(at(doc, &["sources", "allow-git"])) {
        problems.push("`[sources] allow-git` must be empty".to_owned());
    }
    if !empty_list(at(doc, &["sources", "private"])) {
        problems.push("`[sources] private` must be empty".to_owned());
    }
    let orgs = at(doc, &["sources", "allow-org"]).and_then(Item::as_table_like);
    let only_github = orgs.is_some_and(|t| t.iter().all(|(key, _)| key == "github"));
    if !only_github || strings(at(doc, &["sources", "allow-org", "github"])) != Some(vec![GIT_ORG]) {
        problems.push(format!("`[sources] allow-org` is not `{{ github = [\"{GIT_ORG}\"] }}`"));
    }
}

fn check_advisories(doc: &Item, problems: &mut Vec<String>) {
    for (key, required) in [("yanked", "deny"), ("unmaintained", "all"), ("unsound", "all")] {
        if at(doc, &["advisories", key]).and_then(Item::as_str) != Some(required) {
            problems.push(format!("`[advisories] {key}` is not `\"{required}\"`"));
        }
    }
    for (key, _) in at(doc, &["advisories"]).and_then(Item::as_table_like).into_iter().flat_map(TableLike::iter) {
        if !["yanked", "unmaintained", "unsound", "ignore", "unused-ignored-advisory"].contains(&key) {
            problems.push(format!("`[advisories] {key}` can hide advisories; remove it"));
        }
    }
    let entries: Vec<Option<&dyn TableLike>> = match at(doc, &["advisories", "ignore"]) {
        None => Vec::new(),
        Some(Item::Value(Value::Array(entries))) => entries.iter().map(|entry| entry.as_inline_table().map(|t| t as &dyn TableLike)).collect(),
        Some(Item::ArrayOfTables(entries)) => entries.iter().map(|table| Some(table as &dyn TableLike)).collect(),
        Some(_) => {
            problems.push("`[advisories] ignore` is not a list of tables".to_owned());
            Vec::new()
        }
    };
    for (i, entry) in entries.iter().enumerate() {
        let filled = |key: &str| entry.and_then(|t| t.get(key)).and_then(Item::as_str).is_some_and(|text| !text.trim().is_empty());
        if !filled("id") || !filled("reason") {
            problems.push(format!("`[advisories] ignore` entry {} does not name one advisory with `id` and give a `reason`", i + 1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORKER_MANIFEST: &str = include_str!("../../apps/shellcraft-vault-worker/package.json");
    const WORKER_LOCK: &str = include_str!("../../apps/shellcraft-vault-worker/package-lock.json");
    const WORKERD: &str = "node_modules/workerd";
    const WINDOWS_WORKERD: &str = "node_modules/@cloudflare/workerd-windows-64";

    fn worker_lock() -> serde_json::Value {
        serde_json::from_str(WORKER_LOCK).unwrap()
    }

    #[test]
    fn checked_in_worker_lockfile_satisfies_the_gate() {
        assert_eq!(check_worker_npm_licenses(WORKER_LOCK, WORKER_MANIFEST), Ok(()));
    }

    #[test]
    fn worker_lockfile_requires_v3_package_records() {
        let mut lock = worker_lock();
        lock["lockfileVersion"] = 2.into();
        assert_eq!(check_worker_npm_licenses(&lock.to_string(), WORKER_MANIFEST), Err("expected npm lockfile version 3".into()));
        lock["lockfileVersion"] = 3.into();
        lock["packages"].as_object_mut().unwrap().remove("").unwrap();
        assert_eq!(check_worker_npm_licenses(&lock.to_string(), WORKER_MANIFEST), Err("missing root package record".into()));
    }

    #[test]
    fn worker_manifest_requires_an_exact_runtime_dev_dependency_pin() {
        for manifest in [
            r#"{"dependencies":{"workerd":"1.20261201.1"}}"#,
            r#"{"devDependencies":{"workerd":""}}"#,
            r#"{"devDependencies":{"workerd":"^1.20261201.1"}}"#,
            r#"{"devDependencies":{"workerd":"latest"}}"#,
        ] {
            let error = check_worker_npm_licenses(WORKER_LOCK, manifest).unwrap_err();
            assert!(error.contains("must be a nonempty exact version"), "{manifest}: {error}");
        }
    }

    #[test]
    fn worker_lockfile_requires_top_level_runtime_records() {
        let mut lock = worker_lock();
        let removed = lock["packages"].as_object_mut().unwrap().remove(WINDOWS_WORKERD).unwrap();
        let missing = format!("{WINDOWS_WORKERD:?}: missing top-level package record");
        assert_eq!(check_worker_npm_licenses(&lock.to_string(), WORKER_MANIFEST), Err(missing.clone()));
        lock["packages"][format!("{WORKERD}/{WINDOWS_WORKERD}").as_str()] = removed;
        assert_eq!(check_worker_npm_licenses(&lock.to_string(), WORKER_MANIFEST), Err(missing));

        let mut lock = worker_lock();
        lock["packages"].as_object_mut().unwrap().remove(WORKERD).unwrap();
        assert_eq!(check_worker_npm_licenses(&lock.to_string(), WORKER_MANIFEST), Err(format!("{WORKERD:?}: missing top-level package record")));
    }

    #[test]
    fn worker_lockfile_rejects_stale_wrapper_and_platform_versions() {
        for location in [WORKERD, WINDOWS_WORKERD] {
            let mut lock = worker_lock();
            lock["packages"][location]["version"] = "0.0.0".into();
            let error = check_worker_npm_licenses(&lock.to_string(), WORKER_MANIFEST).unwrap_err();
            assert!(error.starts_with(&format!("{location:?}: locked version must match the manifest pin")), "{error}");
        }
    }

    #[test]
    fn worker_lockfile_accepts_an_allowed_license_alternative() {
        let mut lock = worker_lock();
        lock["packages"][WINDOWS_WORKERD]["license"] = "MIT OR GPL-3.0-only".into();
        assert_eq!(check_worker_npm_licenses(&lock.to_string(), WORKER_MANIFEST), Ok(()));
    }

    #[test]
    fn worker_lockfile_validates_spdx_references_in_alternatives() {
        let mut lock = worker_lock();
        for declared in [
            "MIT OR LicenseRef-",
            "MIT OR DocumentRef-:LicenseRef-Custom",
            "MIT OR BSD-3-Clause WITH AdditionRef-",
            "MIT OR BSD-3-Clause WITH DocumentRef-:AdditionRef-Custom",
        ] {
            lock["packages"][WINDOWS_WORKERD]["license"] = declared.into();
            assert_eq!(
                check_worker_npm_licenses(&lock.to_string(), WORKER_MANIFEST),
                Err(format!("{WINDOWS_WORKERD:?}: invalid SPDX license declaration {declared:?}")),
            );
        }

        lock["packages"][WINDOWS_WORKERD]["license"] =
            "MIT OR DocumentRef-External:LicenseRef-Custom WITH DocumentRef-External:AdditionRef-Custom".into();
        assert_eq!(check_worker_npm_licenses(&lock.to_string(), WORKER_MANIFEST), Ok(()));
    }

    #[test]
    fn worker_lockfile_reports_denied_missing_and_invalid_licenses() {
        let mut lock = worker_lock();
        lock["packages"][WINDOWS_WORKERD]["license"] = "MIT AND GPL-3.0-only".into();
        lock["packages"][WORKERD].as_object_mut().unwrap().remove("license").unwrap();
        let nested = "node_modules/workerd/node_modules/example";
        lock["packages"][nested] = serde_json::json!({"license": "SEE LICENSE IN LICENSE"});
        let error = check_worker_npm_licenses(&lock.to_string(), WORKER_MANIFEST).unwrap_err();
        assert_eq!(error.lines().count(), 3);
        assert!(error.contains(&format!("{WINDOWS_WORKERD:?}: license \"MIT AND GPL-3.0-only\" is outside the Craft allowlist")), "{error}");
        assert!(error.contains(&format!("{WORKERD:?}: missing SPDX license declaration")), "{error}");
        assert!(error.contains(&format!("{nested:?}: invalid SPDX license declaration")), "{error}");
    }

    /// A `deny.toml` that follows every rule.
    fn valid() -> String {
        let allow: Vec<String> = CRAFT_ALLOWLIST.iter().map(|id| format!("\"{id}\"")).collect();
        format!(
            "[graph]\nall-features = true\n\n[advisories]\nunmaintained = \"all\"\nunsound = \"all\"\nyanked = \"deny\"\n\n[licenses]\nconfidence-threshold = 0.93\ninclude-dev = true\nallow = [{}]\n\n[sources]\n\
             unknown-registry = \"deny\"\nunknown-git = \"deny\"\nrequired-git-spec = \"rev\"\n\
             allow-registry = [\"{CRATES_IO}\"]\nallow-org = {{ github = [\"storytold\"] }}\n\n[bans]\nwildcards = \"deny\"\n",
            allow.join(", ")
        )
    }

    /// The problems of `valid()` with `from` replaced by `to`, after checking `from` occurs.
    fn with(from: &str, to: &str) -> Vec<String> {
        let base = valid();
        assert!(base.contains(from), "{from:?} is not in the base config");
        check_config(&base.replacen(from, to, 1)).unwrap()
    }

    /// The problems of `valid()` with `extra` added under `[licenses]`.
    fn with_licenses(extra: &str) -> Vec<String> {
        with("confidence-threshold = 0.93\n", &format!("confidence-threshold = 0.93\n{extra}\n"))
    }

    fn one(problems: &[String], word: &str) {
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains(word), "{problems:?}");
    }

    #[test]
    fn the_repository_deny_toml_follows_the_rules() {
        let problems = check_config(include_str!("../../deny.toml")).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        assert!(check_config(&valid()).unwrap().is_empty());
    }

    #[test]
    fn allow_names_exactly_the_craft_allowlist() {
        one(&with("\"MIT\"", "\"MIT\", \"GPL-3.0-only\""), "GPL-3.0-only");
        one(&with("\"MIT\"", "\"MIT\", \"MPL-2.0\""), "exceptions");
        one(&with("\"MIT\"", "\"MIT\", \"MPL-2.0+\""), "exceptions");
        one(&with("\"MIT\", ", ""), "missing `MIT`");
        one(&with("\"Zlib\", ", ""), "missing `Zlib`");
        one(&with("\"MIT-0\", ", ""), "missing `MIT-0`");
        one(&with("\"Unicode-DFS-2016\", ", ""), "missing `Unicode-DFS-2016`");
        one(&with("\"MIT\"", "\"MIT\", 1"), "not a string");
        one(&with("allow = [", "allowed = ["), "missing or is not a list");
    }

    #[test]
    fn identifiers_compare_exactly() {
        let problems = with("\"MIT\"", "\"mit\"");
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].contains("`mit`") && problems[1].contains("missing `MIT`"), "{problems:?}");
        assert_eq!(with("\"MIT\"", "\" MIT\"").len(), 2);
        one(&with_licenses("exceptions = [{ allow = [\"mpl-2.0\"], crate = \"option-ext\" }]"), "mpl-2.0");
    }

    #[test]
    fn mpl_is_accepted_only_for_a_named_third_party_crate() {
        assert!(with_licenses("exceptions = [{ allow = [\"MPL-2.0\"], crate = \"option-ext\" }]").is_empty());
        assert!(with_licenses("exceptions = [{ allow = [\"MPL-2.0+\"], name = \"option-ext\" }]").is_empty());
        let tables = check_config(&format!("{}\n[[licenses.exceptions]]\nallow = [\"MPL-2.0\"]\ncrate = \"option-ext\"\n", valid())).unwrap();
        assert!(tables.is_empty(), "{tables:?}");
        let tables = check_config(&format!("{}\n[[licenses.exceptions]]\nallow = [\"MPL-2.0\"]\nname = \"craft-queue\"\n", valid())).unwrap();
        one(&tables, "craft-queue");
        one(&with_licenses("exceptions = [{ allow = [\"MPL-2.0\"] }]"), "names no crate");
        one(&with_licenses("exceptions = [{ allow = [\"MPL-2.0\"], crate = \" \" }]"), "names no crate");
        one(&with_licenses("exceptions = [{ allow = [\"MPL-2.0\"], crate = \"shellcraft-core\" }]"), "third-party");
        one(&with_licenses("exceptions = [{ allow = [\"MPL-2.0\"], crate = \"craft-queue@0.1.0\" }]"), "third-party");
        one(&with_licenses("exceptions = [{ allow = [\"MPL-2.0\"], crate = \"shellcraft\" }]"), "third-party");
        one(&with_licenses("exceptions = [{ allow = [\"LGPL-2.1\"], crate = \"some-crate\" }]"), "LGPL-2.1");
        one(&with_licenses("exceptions = [{ allow = [], crate = \"option-ext\" }]"), "allows no license");
        one(&with_licenses("exceptions = [{ allow = [1], crate = \"option-ext\" }]"), "not a string");
        one(&with_licenses("exceptions = [\"MPL-2.0\"]"), "is not a table");
        one(&with_licenses("exceptions = \"MPL-2.0\""), "not a list of tables");
    }

    #[test]
    fn nothing_overrides_the_license_check() {
        one(&with("confidence-threshold = 0.93", "confidence-threshold = 0.5"), "confidence-threshold");
        one(&with("confidence-threshold = 0.93\n", ""), "confidence-threshold");
        assert!(with("confidence-threshold = 0.93", "confidence-threshold = 1").is_empty());
        one(&with_licenses("clarify = [{ crate = \"x\", expression = \"MIT\", license-files = [] }]"), "clarify");
        let tables = check_config(&format!("{}\n[[licenses.clarify]]\ncrate = \"x\"\nexpression = \"MIT\"\n", valid())).unwrap();
        one(&tables, "clarify");
        one(&with_licenses("private = { ignore-sources = [\"https://example.com\"] }"), "ignore-sources");
        one(&with_licenses("private = { registries = [\"example\"] }"), "registries");
        assert!(with_licenses("private = { ignore = false, registries = [] }").is_empty());
        assert!(with_licenses("private = {}").is_empty());
        one(&with_licenses("private = { ignore = true }"), "ignore");
        one(&with_licenses("private = { ignore = \"no\" }"), "ignore");
        let tables = check_config(&format!("{}\n[licenses.private]\nignore = true\n", valid())).unwrap();
        one(&tables, "ignore");
    }

    #[test]
    fn dev_and_build_dependencies_are_license_checked() {
        one(&with("include-dev = true\n", ""), "include-dev");
        one(&with("include-dev = true", "include-dev = false"), "include-dev");
        one(&with_licenses("include-build = false"), "include-build");
        assert!(with_licenses("include-build = true").is_empty());
    }

    /// A new empty folder under the system temporary folder that this call created.
    fn scratch(name: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        for attempt in 0u32.. {
            let dir = std::env::temp_dir().join(format!("xtask-licenses-{name}-{}-{nanos}-{attempt}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => return dir,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => panic!("create {}: {e}", dir.display()),
            }
        }
        panic!("no free scratch folder name for {name}")
    }

    #[test]
    fn supplemental_exception_files_are_found_in_the_root_and_its_ancestors() {
        let top = scratch("supplemental");
        let root = top.join("repo");
        std::fs::create_dir_all(root.join(".cargo")).unwrap();
        assert!(supplemental_exceptions(&root).iter().all(|p| !p.starts_with(&top)));
        for (dir, file) in [(&root, "deny.exceptions.toml"), (&root, ".deny.exceptions.toml"), (&top, "deny.exceptions.toml")] {
            std::fs::write(dir.join(file), "exceptions = []\n").unwrap();
            assert!(supplemental_exceptions(&root).contains(&dir.join(file)), "{file} in {}", dir.display());
            std::fs::remove_file(dir.join(file)).unwrap();
        }
        std::fs::write(root.join(".cargo/deny.exceptions.toml"), "exceptions = []\n").unwrap();
        assert!(supplemental_exceptions(&root).contains(&root.join(".cargo/deny.exceptions.toml")));
        std::fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn the_graph_includes_every_crate_and_feature() {
        one(&with("all-features = true", "all-features = false"), "all-features");
        one(&with("all-features = true\n", ""), "all-features");
        one(&with("all-features = true", "all-features = true\nexclude = [\"x\"]"), "exclude");
        one(&with("all-features = true", "all-features = true\nexclude-dev = true"), "exclude-dev");
        one(&with("all-features = true", "all-features = true\nexclude-unpublished = true"), "exclude-unpublished");
        one(&with("all-features = true", "all-features = true\ntargets = [\"x86_64-unknown-linux-gnu\"]"), "targets");
        assert!(with("all-features = true", "all-features = true\nexclude-dev = false\nexclude = []").is_empty());
        assert!(check_config("[licenses\n").is_err());
    }

    #[test]
    fn graph_settings_at_the_top_level_are_rejected() {
        for setting in ["targets = [\"x86_64-unknown-linux-gnu\"]", "exclude = [\"x\"]", "all-features = false", "exclude-dev = true"] {
            one(&with("[graph]\n", &format!("{setting}\n[graph]\n")), "at the top level");
        }
        let table = check_config(&format!("{}\n[[targets]]\ntriple = \"x86_64-unknown-linux-gnu\"\n", valid())).unwrap();
        one(&table, "`targets` at the top level");
    }

    #[test]
    fn sources_are_crates_io_and_storytold_pinned_by_rev() {
        one(&with("unknown-git = \"deny\"", "unknown-git = \"allow\""), "unknown-git");
        one(&with("unknown-registry = \"deny\"", "unknown-registry = \"warn\""), "unknown-registry");
        one(&with("required-git-spec = \"rev\"\n", ""), "required-git-spec");
        one(&with("required-git-spec = \"rev\"", "required-git-spec = \"branch\""), "required-git-spec");
        one(&with("index\"]", "index\", \"https://example.com/index\"]"), "allow-registry");
        one(&with("[bans]", "allow-git = [\"https://github.com/anyone/fork\"]\n\n[bans]"), "allow-git");
        one(&with("[bans]", "private = [\"https://example.com\"]\n\n[bans]"), "private");
        one(&with("[\"storytold\"]", "[\"storytold\", \"anyone\"]"), "allow-org");
        one(&with("[\"storytold\"] }", "[\"storytold\"], gitlab = [\"anyone\"] }"), "allow-org");
        one(&with("allow-org = { github = [\"storytold\"] }\n", ""), "allow-org");
        one(&with("wildcards = \"deny\"", "wildcards = \"allow\""), "wildcards");
    }

    #[test]
    fn the_advisory_check_reports_everything_but_named_advisories() {
        let ignore = |entry: &str| with("yanked = \"deny\"\n", &format!("yanked = \"deny\"\nignore = [{entry}]\n"));
        assert!(ignore("{ id = \"RUSTSEC-2026-0543\", reason = \"why\" }").is_empty());
        one(&ignore("\"RUSTSEC-2026-0543\""), "ignore");
        one(&ignore("{ id = \"RUSTSEC-2026-0543\" }"), "reason");
        one(&ignore("{ id = \"RUSTSEC-2026-0543\", reason = \" \" }"), "reason");
        one(&ignore("{ crate = \"some-crate@1.0.0\", reason = \"why\" }"), "`id`");
        let tables = |fields: &str| check_config(&format!("{}\n[[advisories.ignore]]\n{fields}", valid())).unwrap();
        assert!(tables("id = \"RUSTSEC-2026-0543\"\nreason = \"why\"\n").is_empty());
        one(&tables("id = \"RUSTSEC-2026-0543\"\n"), "reason");
        one(&with("yanked = \"deny\"\n", "yanked = \"deny\"\nignore = \"all\"\n"), "not a list of tables");
        one(&with("yanked = \"deny\"", "yanked = \"warn\""), "yanked");
        for (key, line) in [("yanked", "yanked = \"deny\"\n"), ("unmaintained", "unmaintained = \"all\"\n"), ("unsound", "unsound = \"all\"\n")] {
            one(&with(line, ""), key);
        }
        one(&with("unmaintained = \"all\"", "unmaintained = \"workspace\""), "unmaintained");
        one(&with("unsound = \"all\"", "unsound = \"none\""), "unsound");
        for setting in ["disable-yank-checking = true", "db-urls = []"] {
            one(&with("yanked = \"deny\"\n", &format!("yanked = \"deny\"\n{setting}\n")), "hide advisories");
        }
    }

    #[test]
    fn a_path_dependency_outside_the_workspace_is_reported() {
        let metadata = |local: &str| {
            format!(
                r#"{{"workspace_members":["app"],"packages":[
                {{"name":"shellcraft","id":"app","source":null,"manifest_path":"/w/app/Cargo.toml"}},
                {{"name":"serde","id":"serde","source":"registry+https://github.com/rust-lang/crates.io-index","manifest_path":"/r/serde/Cargo.toml"}}{local}]}}"#
            )
        };
        assert!(path_dependencies(metadata("").as_bytes()).unwrap().is_empty());
        let local = r#",{"name":"helper","id":"helper","source":null,"manifest_path":"/elsewhere/helper/Cargo.toml"}"#;
        assert_eq!(path_dependencies(metadata(local).as_bytes()).unwrap(), ["helper (/elsewhere/helper/Cargo.toml)"]);
        assert!(path_dependencies(br#"{"packages":[]}"#).is_err());
        assert!(path_dependencies(br#"{"workspace_members":[]}"#).is_err());
    }

    #[test]
    fn a_crate_with_an_mpl_exception_comes_from_crates_io() {
        let metadata = |name: &str, source: &str| format!(r#"{{"packages":[{{"name":"{name}","version":"0.2.0","source":{source}}}]}}"#);
        let found = |deny: &str, name: &str, source: &str| exceptions_not_from_crates_io(deny, metadata(name, source).as_bytes()).unwrap();
        let mpl = "[licenses]\nexceptions = [{ allow = [\"MPL-2.0\"], crate = \"option-ext\" }]\n";
        let crates_io = format!("\"registry+{CRATES_IO}\"");
        let fork = "\"git+https://github.com/storytold/craft-libs?rev=1#1\"";
        assert!(found(mpl, "option-ext", &crates_io).is_empty());
        assert!(found(mpl, "other", fork).is_empty());
        for deny in [
            mpl,
            "[licenses]\nexceptions = [{ allow = [\"MIT\", \"MPL-2.0+\"], crate = \"option-ext@0.2.0\" }]\n",
            "[[licenses.exceptions]]\nallow = [\"MPL-2.0\"]\nname = \"option-ext\"\nversion = \"0.2\"\n",
        ] {
            one(&found(deny, "option-ext", fork), "option-ext 0.2.0 (git+https://github.com/storytold/craft-libs?rev=1#1)");
        }
        one(&found(mpl, "option-ext", "null"), "no source");
        assert!(found("[licenses]\nexceptions = [{ allow = [\"MIT\"], crate = \"option-ext\" }]\n", "option-ext", fork).is_empty());
        assert!(exceptions_not_from_crates_io(mpl, br#"{"workspace_members":[]}"#).is_err());
    }

    #[test]
    fn first_party_names() {
        assert!(first_party("shellcraft") && first_party("shellcraft-vt") && first_party("craft-pty:0.1"));
        assert!(first_party("xtask") && first_party("craft") && first_party("craft@0.1.0"));
        assert!(!first_party("option-ext") && !first_party("shellcraftish") && !first_party("minecraft-x"));
        assert!(!first_party("xtask-helper") && !first_party("crafty"));
    }
}
