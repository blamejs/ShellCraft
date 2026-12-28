//! Source-level guard for the modules declared in the Hot-path modules table.

use std::collections::BTreeSet;
use std::fs::{self, File, Metadata};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use craft_xtask::assets;
use craft_xtask::runner::StepLog;
use proc_macro2::{Delimiter, Spacing, TokenStream, TokenTree};

const HEADING: &str = "### Hot-path modules";
const MAX_SOURCE_BYTES: u64 = 8 * 1024 * 1024;

pub fn run(root: &Path, log: &mut StepLog) -> Result<(), String> {
    log.command("scan ShellCraft hot-path Rust modules");
    let modules = modules(&read_text(&root.join("AGENTS.md"))?)?;
    let root = root.canonicalize().map_err(|error| format!("Could not open workspace: {error}"))?;
    let listed = list_paths(&root, &modules)?;
    let mut rust_files = BTreeSet::new();
    for module in modules {
        let mut found = false;
        for path in listed.iter().map(Path::new).filter(|path| path.starts_with(&module) && is_rust(path)) {
            if is_regular_source(&root, path)? {
                rust_files.insert(root.join(path));
                found = true;
            }
        }
        if !found {
            return Err(format!("No Rust sources found for declared hot-path module {module}."));
        }
    }
    let mut locks = 0;
    for file in rust_files {
        let source = read_text(&file)?;
        let display = file.strip_prefix(&root).unwrap_or(&file).display();
        for finding in scan(&source).map_err(|error| format!("Could not scan {display}: {error}"))? {
            let (kind, detail) = match finding.kind {
                Kind::Lock => {
                    locks += 1;
                    ("error", "explicit lock in a hot-path module")
                }
                Kind::Allocation => ("warning", "possible allocation in a hot-path module"),
            };
            println!("{display}:{}: {kind}: {detail} ({})", finding.line, finding.name);
        }
    }
    if locks > 0 { Err(format!("Hot-path modules use {locks} explicit lock identifiers.")) } else { Ok(()) }
}

fn is_rust(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "rs")
}

/// Keep the raw Git paths so that a linked source is an error, rather than disappearing from the scan.
fn list_paths(root: &Path, modules: &[String]) -> Result<Vec<String>, String> {
    let max = crate::scan::POLICY.max_git_output_bytes;
    let mut git = Command::new("git")
        .current_dir(root)
        .args(["--literal-pathspecs", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--"])
        .args(modules)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| format!("Could not start git ls-files: {error}"))?;
    let mut bytes = Vec::new();
    let read = git
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("missing git output pipe"))
        .and_then(|stdout| stdout.take(u64::try_from(max).unwrap_or(u64::MAX).saturating_add(1)).read_to_end(&mut bytes));
    if read.is_err() || bytes.len() > max {
        let _ = git.kill();
    }
    let status = git.wait().map_err(|error| format!("Could not wait for git ls-files: {error}"))?;
    read.map_err(|error| format!("Could not read git ls-files: {error}"))?;
    if bytes.len() > max {
        return Err(format!("git ls-files exceeded {max} bytes."));
    }
    if !status.success() {
        return Err(format!("git ls-files exited with {status}."));
    }
    assets::parse_ls_files(&bytes).map_err(|error| error.to_string())
}

fn is_regular_source(root: &Path, path: &Path) -> Result<bool, String> {
    let mut prefix = PathBuf::from(root);
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        let Component::Normal(part) = component else { return Err(format!("Not a workspace path: {}", path.display())) };
        prefix.push(part);
        let metadata = match fs::symlink_metadata(&prefix) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(format!("Could not inspect {}: {error}", prefix.display())),
        };
        if is_link(&metadata) {
            return Err(format!("Linked path in a hot-path module: {}", prefix.display()));
        }
        if components.peek().is_none() {
            return Ok(metadata.is_file());
        }
    }
    Ok(false)
}

fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x0400;
        metadata.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn read_text(path: &Path) -> Result<String, String> {
    let fail = |error: std::io::Error| format!("Could not read {}: {error}", path.display());
    if !std::fs::metadata(path).map_err(fail)?.is_file() {
        return Err(format!("Not a regular file: {}", path.display()));
    }
    let file = File::open(path).map_err(fail)?;
    let mut contents = String::new();
    file.take(MAX_SOURCE_BYTES + 1).read_to_string(&mut contents).map_err(fail)?;
    if contents.len() as u64 > MAX_SOURCE_BYTES {
        return Err(format!("Hot-path file exceeds {MAX_SOURCE_BYTES} bytes: {}", path.display()));
    }
    Ok(contents)
}

fn modules(agents: &str) -> Result<Vec<String>, String> {
    let mut lines = agents.lines().map(str::trim);
    lines.find(|line| *line == HEADING).ok_or_else(|| format!("AGENTS.md is missing the {HEADING} heading."))?;
    let section = lines.take_while(|line| !line.starts_with('#'));
    let mut table = section.skip_while(|line| row_cells(line).is_none_or(|(first, _)| first != "Module"));
    table.next().ok_or_else(|| "AGENTS.md is missing the hot-path module table.".to_owned())?;
    let separator = table.next().ok_or_else(|| "AGENTS.md is missing the hot-path table separator.".to_owned())?;
    let valid_column = |cell: &str| {
        let dashes = cell.trim().trim_matches(':');
        !dashes.is_empty() && dashes.bytes().all(|byte| byte == b'-')
    };
    if !row_cells(separator).is_some_and(|(first, second)| valid_column(first) && valid_column(second)) {
        return Err("AGENTS.md has an invalid hot-path table separator.".into());
    }
    let modules: Vec<_> = table
        .take_while(|line| !line.is_empty())
        .map(|row| {
            let (cell, _) = row_cells(row).ok_or_else(|| format!("Invalid hot-path table row in AGENTS.md: {row}"))?;
            let path = cell.strip_prefix('`').and_then(|cell| cell.strip_suffix('`')).unwrap_or_default();
            if path.is_empty() || path.contains('\\') || Path::new(path).components().any(|part| !matches!(part, Component::Normal(_))) {
                return Err(format!("Invalid hot-path module in AGENTS.md: {cell}"));
            }
            Ok(path.to_owned())
        })
        .collect::<Result<_, _>>()?;
    if modules.is_empty() {
        return Err("AGENTS.md must declare at least one hot-path module.".into());
    }
    Ok(modules)
}

fn row_cells(row: &str) -> Option<(&str, &str)> {
    let (first, second) = row.trim_matches('|').split_once('|')?;
    Some((first.trim(), second.trim()))
}

#[derive(Debug, PartialEq, Eq)]
enum Kind {
    Lock,
    Allocation,
}

#[derive(Debug, PartialEq, Eq)]
struct Finding {
    kind: Kind,
    line: usize,
    name: String,
}

fn scan(source: &str) -> Result<Vec<Finding>, proc_macro2::LexError> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let (source, skipped_lines) = if source.strip_prefix("#!").is_some_and(|rest| !starts_with_inner_attribute(rest)) {
        (source.split_once('\n').map_or("", |(_, rest)| rest), 1)
    } else {
        (source, 0)
    };
    let mut findings = Vec::new();
    let mut pending = vec![source.parse::<TokenStream>()?];
    while let Some(stream) = pending.pop() {
        let tokens: Vec<_> = stream.into_iter().collect();
        for (index, token) in tokens.iter().enumerate() {
            match token {
                TokenTree::Group(group) => pending.push(group.stream()),
                TokenTree::Ident(ident) => {
                    let name = ident.to_string();
                    let name = name.strip_prefix("r#").unwrap_or(&name);
                    let before = index.checked_sub(1).and_then(|index| tokens.get(index));
                    let after = tokens.get(index + 1);
                    let punctuation = |token: Option<&TokenTree>, expected| matches!(token, Some(TokenTree::Punct(punctuation)) if punctuation.as_char() == expected);
                    let after_dot = punctuation(before, '.');
                    let macro_call = punctuation(after, '!') && matches!(tokens.get(index + 2), Some(TokenTree::Group(_)));
                    let call = || call_after(&tokens[index + 1..]);
                    let (kind, name) = match name {
                        "Mutex" | "RwLock" => (Kind::Lock, name),
                        "vec" | "format" if macro_call => (Kind::Allocation, name),
                        "collect" | "clone" | "push" | "to_string" if after_dot && call() => (Kind::Allocation, name),
                        "new" if call() && constructor_of(&tokens[..index], "Box") => (Kind::Allocation, "Box::new"),
                        "from" if call() && constructor_of(&tokens[..index], "String") => (Kind::Allocation, "String::from"),
                        _ => continue,
                    };
                    findings.push(Finding { kind, line: skipped_lines + ident.span().start().line, name: name.to_owned() });
                }
                _ => {}
            }
        }
    }
    findings.sort_by_key(|finding| finding.line);
    Ok(findings)
}

fn call_after(suffix: &[TokenTree]) -> bool {
    let arguments = |tokens: &[TokenTree]| matches!(tokens.first(), Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Parenthesis);
    if arguments(suffix) {
        return true;
    }
    let [TokenTree::Punct(first), TokenTree::Punct(second), TokenTree::Punct(angle), rest @ ..] = suffix else { return false };
    if first.as_char() != ':' || second.as_char() != ':' || angle.as_char() != '<' {
        return false;
    }
    let mut depth = 1;
    for (index, token) in rest.iter().enumerate() {
        let TokenTree::Punct(punctuation) = token else { continue };
        match punctuation.as_char() {
            '<' => depth += 1,
            '>' if !follows_joint_dash(rest, index) => {
                depth -= 1;
                if depth == 0 {
                    return arguments(&rest[index + 1..]);
                }
            }
            _ => {}
        }
    }
    false
}

fn constructor_of(prefix: &[TokenTree], container: &str) -> bool {
    let Some(owner) = without_colons(prefix) else { return false };
    if matches!(owner.last(), Some(TokenTree::Punct(punctuation)) if punctuation.as_char() == '>') {
        let mut depth = 0;
        for (index, token) in owner.iter().enumerate().rev() {
            let TokenTree::Punct(punctuation) = token else { continue };
            match punctuation.as_char() {
                '>' if !follows_joint_dash(owner, index) => depth += 1,
                '<' => {
                    depth -= 1;
                    if depth == 0 {
                        return matches!(
                            without_colons(&owner[..index]).and_then(|path| path.last()),
                            Some(TokenTree::Ident(ident)) if ident == container
                        );
                    }
                }
                _ => {}
            }
        }
        return false;
    }
    matches!(owner.last(), Some(TokenTree::Ident(ident)) if ident == container)
}

fn without_colons(prefix: &[TokenTree]) -> Option<&[TokenTree]> {
    let [owner @ .., TokenTree::Punct(first), TokenTree::Punct(second)] = prefix else { return None };
    (first.as_char() == ':' && second.as_char() == ':').then_some(owner)
}

fn follows_joint_dash(tokens: &[TokenTree], index: usize) -> bool {
    index.checked_sub(1).and_then(|before| tokens.get(before)).is_some_and(
        |token| matches!(token, TokenTree::Punct(punctuation) if punctuation.as_char() == '-' && punctuation.spacing() == Spacing::Joint),
    )
}

fn starts_with_inner_attribute(rest: &str) -> bool {
    rest.trim_start().starts_with('[')
        || rest
            .parse::<TokenStream>()
            .is_ok_and(|tokens| matches!(tokens.into_iter().next(), Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Bracket))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_and_strings_do_not_create_findings() {
        let source = r#"
// Mutex RwLock vec!
const TEXT: &str = "Mutex::new and vec![]";
fn draw() {
    let guard = std::sync::RwLock::new(0);
    let copy = Box::<Option<u8>>::new(Some(1));
}
"#;
        let findings = scan(source).unwrap();
        assert_eq!(
            findings,
            [Finding { kind: Kind::Lock, line: 5, name: "RwLock".into() }, Finding { kind: Kind::Allocation, line: 6, name: "Box::new".into() }]
        );
    }

    #[test]
    fn path_table_rejects_an_outside_module() {
        let error = modules("### Hot-path modules\n| Module | Reason |\n|---|---|\n  | `../outside` | test |\n").unwrap_err();
        assert!(error.contains("../outside"), "{error}");
    }

    #[test]
    fn formatted_table_keeps_both_module_scopes() {
        let agents = "### Hot-path modules\nModule | Reason\n :--- | ---: \n | `crates/a/src` | input |\n`crates/b/src` | output\n";
        assert_eq!(modules(agents).unwrap(), ["crates/a/src", "crates/b/src"]);
    }

    #[test]
    fn lock_names_in_a_shebang_do_not_change_the_code_diagnostics() {
        let source = "\u{feff}#!/usr/bin/env -S RUST_LOG=Mutex rust-script\n#![allow(dead_code)]\ntype Shared = std::sync::RwLock<()>;";
        assert_eq!(scan(source).unwrap(), [Finding { kind: Kind::Lock, line: 3, name: "RwLock".into() }]);
    }

    #[test]
    fn a_commented_inner_attribute_remains_rust_source() {
        let source = "#! /* comment\nover two lines */ [allow(dead_code)]\ntype Shared = std::sync::RwLock<()>;";
        assert_eq!(scan(source).unwrap(), [Finding { kind: Kind::Lock, line: 3, name: "RwLock".into() }]);
    }

    #[test]
    fn an_empty_table_cannot_disable_the_check() {
        let agents = "### Hot-path modules\n| Module | Reason |\n| --- | --- |\n\n| `crates/a/src` | input |\n";
        assert!(modules(agents).unwrap_err().contains("at least one hot-path module"));
    }

    #[test]
    fn allocation_advisories_require_a_call() {
        let source = "let write = state.push;\nlet differs = vec != other;\nlet values = items.collect::<Vec<_>>();";
        assert_eq!(scan(source).unwrap(), [Finding { kind: Kind::Allocation, line: 3, name: "collect".into() }]);
    }

    #[test]
    fn function_return_arrows_do_not_close_generic_arguments() {
        let source = "let callbacks = items.collect::<Vec<fn() -> u8>>();\nlet callback = Box::<fn() -> u8>::new(one);";
        assert_eq!(
            scan(source).unwrap(),
            [
                Finding { kind: Kind::Allocation, line: 1, name: "collect".into() },
                Finding { kind: Kind::Allocation, line: 2, name: "Box::new".into() }
            ]
        );
    }
}
