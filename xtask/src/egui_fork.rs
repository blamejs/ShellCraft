//! `cargo xtask egui-fork`: every egui package in `Cargo.lock` comes from the egui fork that the
//! pinned craft-libs rev is built with, and every other pinned package comes from its pinned rev.
//!
//! `craft::egui_fork` defines the fork's URL (`GIT`), its revision (`REV`) and the packages patched
//! to it (`PACKAGES`) at the craft-libs rev that the root `Cargo.toml` pins, and `check_lockfile`,
//! which checks a lockfile against them. The root `[patch.crates-io]` points those packages at the
//! fork.
//!
//! The step also fails when `Cargo.lock` holds:
//! - a package from craft-libs at a rev other than the one `[workspace.dependencies]` pins for
//!   `craft`;
//! - a package from the egui fork's repository at a rev other than `REV`, whether or not it is in
//!   `PACKAGES`;
//! - a `winit` package that does not come from the repository and rev the root `[patch.crates-io]`
//!   names for `winit`;
//! - more than one version of the `windows` crate.
//!
//! The pin checks include unused patches. The package counts and `windows` version check include
//! resolved packages only.

use std::io::Read;
use std::path::Path;

use craft_xtask::runner::StepLog;
use toml_edit::{Document, Item};

/// The largest `Cargo.toml` or `Cargo.lock` the step reads.
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// The package whose versions must not differ in `Cargo.lock`.
const WINDOWS: &str = "windows";

/// A git repository and rev that packages in `Cargo.lock` must come from.
struct Pin {
    /// What the pin is, for messages.
    what: &'static str,
    /// The repository URL as the manifest names it.
    git: String,
    /// The pinned rev: a full commit or a prefix of one.
    rev: String,
    /// Packages that must come from this repository, whatever their source in the lockfile.
    names: &'static [&'static str],
}

/// What [`check_packages`] found in a lockfile that passed.
#[derive(Debug, PartialEq, Eq)]
struct Found {
    /// Packages whose names are in `craft::egui_fork::PACKAGES`.
    fork: usize,
    /// Packages from craft-libs.
    craft_libs: usize,
}

/// Checks `Cargo.lock` at the workspace root against the pins in the root `Cargo.toml`.
pub fn run(root: &Path, log: &mut StepLog) -> Result<(), String> {
    log.command("cargo xtask egui-fork");
    let manifest = read_capped(&root.join("Cargo.toml"))?;
    let lock = read_capped(&root.join("Cargo.lock"))?;
    craft::egui_fork::check_lockfile(&lock)?;
    let found = check_packages(&lock, &pins(&manifest)?)?;
    let total = craft::egui_fork::PACKAGES.len();
    match found.fork {
        0 => println!("egui-fork: Cargo.lock holds none of the {total} egui packages"),
        n => println!(
            "egui-fork: Cargo.lock holds {n} of the {total} egui packages, and all of them come from {} at {}",
            craft::egui_fork::GIT,
            craft::egui_fork::REV
        ),
    }
    println!("egui-fork: all {} craft-libs packages come from the pinned rev", found.craft_libs);
    Ok(())
}

/// The text of the file at `path`, or an error when it cannot be read or is larger than
/// [`MAX_FILE_BYTES`].
fn read_capped(path: &Path) -> Result<String, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut text = String::new();
    file.take(MAX_FILE_BYTES + 1).read_to_string(&mut text).map_err(|e| format!("read {}: {e}", path.display()))?;
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err(format!("{} is larger than {MAX_FILE_BYTES} bytes", path.display()));
    }
    Ok(text)
}

/// The pins in the root manifest `manifest`: craft-libs from the `craft` entry of
/// `[workspace.dependencies]`, the egui fork from `craft::egui_fork`, and winit from the `winit`
/// entry of `[patch.crates-io]`.
fn pins(manifest: &str) -> Result<Vec<Pin>, String> {
    let doc = Document::parse(manifest).map_err(|e| format!("Cargo.toml does not parse: {e}"))?;
    let entry = |table: [&str; 2], name: &str| -> Result<(String, String), String> {
        let item = doc.get(table[0]).and_then(|t| t.get(table[1])).and_then(|t| t.get(name));
        let field = |key: &str| item.and_then(|i| i.get(key)).and_then(Item::as_str).filter(|v| !v.is_empty()).map(str::to_owned);
        match (field("git"), field("rev")) {
            (Some(git), Some(rev)) => Ok((git, rev)),
            _ => Err(format!("Cargo.toml has no `{name}` entry with `git` and `rev` in [{}.{}]", table[0], table[1])),
        }
    };
    let (craft_git, craft_rev) = entry(["workspace", "dependencies"], "craft")?;
    let (winit_git, winit_rev) = entry(["patch", "crates-io"], "winit")?;
    Ok(vec![
        Pin { what: "craft-libs", git: craft_git, rev: craft_rev, names: &[] },
        Pin {
            what: "the egui fork",
            git: craft::egui_fork::GIT.to_owned(),
            rev: craft::egui_fork::REV.to_owned(),
            names: craft::egui_fork::PACKAGES,
        },
        Pin { what: "winit", git: winit_git, rev: winit_rev, names: &["winit"] },
    ])
}

/// Checks the packages of the lockfile `lock` against `pins` and the `windows` rule. Err lists
/// every package that breaks a rule.
fn check_packages(lock: &str, pins: &[Pin]) -> Result<Found, String> {
    let doc = Document::parse(lock).map_err(|e| format!("Cargo.lock does not parse: {e}"))?;
    let packages = doc.get("package").and_then(Item::as_array_of_tables).ok_or("Cargo.lock has no [[package]] tables")?;
    let unused = doc.get("patch").and_then(|patch| patch.get("unused")).and_then(Item::as_array_of_tables);
    let mut found = Found { fork: 0, craft_libs: 0 };
    let mut windows = Vec::new();
    let mut bad = Vec::new();
    for (position, package) in packages.iter().chain(unused.into_iter().flat_map(|patches| patches.iter())).enumerate() {
        let resolved = position < packages.len();
        let name = package.get("name").and_then(Item::as_str).unwrap_or("?");
        let version = package.get("version").and_then(Item::as_str).unwrap_or("?");
        let source = package.get("source").and_then(Item::as_str);
        if resolved && craft::egui_fork::PACKAGES.contains(&name) {
            found.fork += 1;
        }
        if resolved && name == WINDOWS {
            windows.push(version);
        }
        let git = source.and_then(git_source);
        for (index, pin) in pins.iter().enumerate() {
            match git {
                Some((url, commit)) if same_repository(url, &pin.git) => {
                    if resolved && index == 0 {
                        found.craft_libs += 1;
                    }
                    if !commit.starts_with(pin.rev.as_str()) {
                        bad.push(format!("  {name} {version}: {} at {commit}, not the pinned {}", pin.what, pin.rev));
                    }
                }
                _ if pin.names.contains(&name) => {
                    bad.push(format!("  {name} {version}: {}, not {} {} at {}", source.unwrap_or("(a path)"), pin.what, pin.git, pin.rev));
                }
                _ => {}
            }
        }
    }
    if windows.len() > 1 {
        bad.push(format!("  {WINDOWS}: {} versions ({}); every crate must use the same version", windows.len(), windows.join(", ")));
    }
    if bad.is_empty() {
        return Ok(found);
    }
    Err(format!("Cargo.lock has packages from other revs or duplicate versions:\n{}", bad.join("\n")))
}

/// The repository URL and the commit of a lockfile `source` of the form `git+<url>?<query>#<commit>`,
/// or `None` for any other source.
fn git_source(source: &str) -> Option<(&str, &str)> {
    let (left, commit) = source.strip_prefix("git+")?.split_once('#')?;
    let url = left.split_once('?').map_or(left, |(url, _)| url);
    Some((url, commit))
}

/// Whether two repository URLs name the same repository, ignoring letter case, a trailing `/` and a
/// trailing `.git`.
fn same_repository(a: &str, b: &str) -> bool {
    let a = a.trim_end_matches('/').trim_end_matches(".git");
    let b = b.trim_end_matches('/').trim_end_matches(".git");
    a.eq_ignore_ascii_case(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CRAFT: &str = "https://github.com/storytold/craft-libs";
    const CRAFT_REV: &str = "1111111111111111111111111111111111111111";
    const WINIT: &str = "https://github.com/storytold/winit.git";
    const WINIT_REV: &str = "2222222222222222222222222222222222222222";

    fn manifest() -> String {
        format!(
            "[workspace.dependencies]\ncraft = {{ git = \"{CRAFT}\", rev = \"{CRAFT_REV}\", default-features = false }}\n\n\
             [patch.crates-io]\nwinit = {{ git = \"{WINIT}\", rev = \"{WINIT_REV}\" }}\n"
        )
    }

    fn package(name: &str, version: &str, source: Option<String>) -> String {
        match source {
            Some(source) => format!("[[package]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = \"{source}\"\n\n"),
            None => format!("[[package]]\nname = \"{name}\"\nversion = \"{version}\"\n\n"),
        }
    }

    fn git(url: &str, rev: &str) -> Option<String> {
        Some(format!("git+{url}?rev={rev}#{rev}"))
    }

    fn fork() -> Option<String> {
        git(craft::egui_fork::GIT, craft::egui_fork::REV)
    }

    fn registry() -> Option<String> {
        Some("registry+https://github.com/rust-lang/crates.io-index".to_owned())
    }

    /// A lockfile that passes: the workspace, two craft-libs crates, two fork packages, winit,
    /// one `windows` and two versions of another crate.
    fn good() -> String {
        [
            package("xtask", "0.1.0", None),
            package("craft", "0.1.0", git(CRAFT, CRAFT_REV)),
            package("craft-theme", "0.1.0", git(CRAFT, CRAFT_REV)),
            package("emath", "0.37.0", fork()),
            package("ecolor", "0.37.0", fork()),
            package("egui-plot", "0.37.0", registry()),
            package("winit", "0.30.12", git(WINIT, WINIT_REV)),
            package("windows", "0.62.2", registry()),
            package("windows-sys", "0.59.0", registry()),
            package("windows-sys", "0.61.2", registry()),
        ]
        .concat()
    }

    fn check(lock: &str) -> Result<Found, String> {
        check_packages(lock, &pins(&manifest()).unwrap())
    }

    #[test]
    fn counts_only_the_packages_on_the_fork_list() {
        assert_eq!(check(&good()), Ok(Found { fork: 2, craft_libs: 2 }));
        assert_eq!(check(&package("xtask", "0.1.0", None)), Ok(Found { fork: 0, craft_libs: 0 }));
    }

    #[test]
    fn unused_fork_patches_are_checked_without_counting_them() {
        let unused = |source| package("eframe", "0.37.0", source).replacen("[[package]]", "[[patch.unused]]", 1);
        assert_eq!(check(&(good() + &unused(fork()))), check(&good()));
        let lock = good() + &unused(git(craft::egui_fork::GIT, "3333333333333333333333333333333333333333"));
        let err = check(&lock).unwrap_err();
        assert!(err.contains("eframe 0.37.0: the egui fork at 3333"), "{err}");
    }

    #[test]
    fn a_craft_libs_package_at_another_rev_fails() {
        let other = "3333333333333333333333333333333333333333";
        let lock = good() + &package("craft-host", "0.1.0", git(CRAFT, other));
        let err = check(&lock).unwrap_err();
        assert!(err.contains("craft-host 0.1.0: craft-libs at 3333"), "{err}");
        let spelled = good() + &package("craft-host", "0.1.0", git("https://github.com/Storytold/craft-libs.git/", other));
        assert!(check(&spelled).unwrap_err().contains("craft-host"));
    }

    #[test]
    fn a_package_from_the_egui_fork_at_another_rev_fails_even_off_the_list() {
        let other = "4444444444444444444444444444444444444444";
        let lock = good() + &package("egui_plot", "0.37.0", git(craft::egui_fork::GIT, other));
        let err = check(&lock).unwrap_err();
        assert!(err.contains("egui_plot 0.37.0: the egui fork at 4444"), "{err}");
    }

    #[test]
    fn winit_from_anywhere_but_the_patched_rev_fails() {
        let without = good().replace(&package("winit", "0.30.12", git(WINIT, WINIT_REV)), "");
        assert!(check(&without).is_ok());
        let registry_winit = without.clone() + &package("winit", "0.30.12", registry());
        assert!(check(&registry_winit).unwrap_err().contains("winit 0.30.12: registry+"));
        let other_rev = without + &package("winit", "0.30.12", git(WINIT, "5555555555555555555555555555555555555555"));
        assert!(check(&other_rev).unwrap_err().contains("winit 0.30.12: winit at 5555"));
    }

    #[test]
    fn two_versions_of_windows_fail() {
        let lock = good() + &package("windows", "0.54.0", registry());
        let err = check(&lock).unwrap_err();
        assert!(err.contains("windows: 2 versions (0.62.2, 0.54.0)"), "{err}");
    }

    #[test]
    fn a_lockfile_that_does_not_parse_or_has_no_packages_fails() {
        assert!(check("[[package]\n").unwrap_err().contains("does not parse"));
        assert!(check("version = 4\n").unwrap_err().contains("no [[package]]"));
    }

    #[test]
    fn a_manifest_without_the_pins_fails() {
        let err = pins("[workspace.dependencies]\ncraft = { path = \"craft\" }\n").err().unwrap();
        assert!(err.contains("no `craft` entry"), "{err}");
        let err = pins(&manifest().replace("winit", "winit2")).err().unwrap();
        assert!(err.contains("no `winit` entry"), "{err}");
    }

    #[test]
    fn reads_a_file_up_to_the_limit_only() {
        let dir = std::env::temp_dir().join(format!("xtask-egui-fork-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("small");
        std::fs::write(&small, "abc").unwrap();
        assert_eq!(read_capped(&small).unwrap(), "abc");
        let large = dir.join("large");
        let file = std::fs::File::create(&large).unwrap();
        file.set_len(MAX_FILE_BYTES + 1).unwrap();
        assert!(read_capped(&large).unwrap_err().contains("larger than"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
