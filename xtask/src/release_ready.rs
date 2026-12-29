//! `cargo xtask release-ready` counts the pull requests merged into `main` since the previous alpha
//! tag, or since the root commit while no alpha tag exists. A readiness run exits 0 only when
//! a previous alpha tag exists and at least [`MIN_PULL_REQUESTS`] have merged since it.
//!
//! An alpha tag is `v<version>-alpha.<n>`, such as `v0.1.0-alpha.1`. The previous alpha tag is the
//! highest alpha tag, by version, that is the counted revision or one of its ancestors. A pull
//! request counts when its merge commit is in `<previous tag>..<revision>`, or is the revision or
//! one of its ancestors when there is no previous tag. The pull requests come from every page of
//! `gh api repos/{owner}/{repo}/pulls?state=closed&base=main`, so `gh` must be signed in or
//! `GH_TOKEN` set. The repository is the one `gh` finds for the workspace, or `GH_REPO`.
//!
//! ```text
//! cargo xtask release-ready                                  # counts up to origin/main
//! cargo xtask release-ready --ref HEAD --tag v0.1.0-alpha.2
//! ```
//!
//! `--ref` names the revision to count up to (default `origin/main`). `--tag` names the alpha tag
//! being released, which is never taken as the previous one. The command prints the count, the
//! pull requests as a Markdown list with each title in a code span and each author as a mention,
//! and whether an alpha is ready. Before the first alpha tag it also prints that the first alpha
//! needs its signing identities, its update signing keys and the self-updater, which the command
//! does not check, and it exits 1 whatever the count.
//!
//! It stops with an error before it counts when the clone is shallow, when the alpha tags in the
//! clone differ from the alpha tags on GitHub (a tag on one side only, or a tag that points at
//! another object), or, without `--ref`, when `origin/main` differs from `main` on GitHub. The tag
//! named by `--tag` is left out of the tag comparison. The exit code is 0 when ready, 1 when not
//! ready, and 2 on an error. `--help` and `-h` print the options without checking readiness.
//!
//! Each run runs on the caller's thread and makes one `gh` request for `main`, one per 100 alpha
//! tags and one per 100 closed pull requests the repository has ever had, so the pull request
//! requests grow with the repository's whole history. It runs five `git` commands.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, ExitCode};

use crate::version;

/// The pull requests an alpha release needs since the previous alpha tag.
pub const MIN_PULL_REQUESTS: usize = 50;

/// Every closed pull request into `main`, 100 to a page, printed as one JSON object per line for
/// each merged one.
const PULLS_ENDPOINT: &str = "repos/{owner}/{repo}/pulls?state=closed&base=main&per_page=100";
const PULLS_JQ: &str = ".[] | select(.merged_at != null) | {number, title, author: .user.login, merge_commit: .merge_commit_sha}";

/// Every tag on GitHub whose name starts with `v`, printed as `<ref> <object>` lines.
const TAGS_ENDPOINT: &str = "repos/{owner}/{repo}/git/matching-refs/tags/v";
const TAGS_JQ: &str = r#".[] | "\(.ref) \(.object.sha)""#;

/// The commit `main` points at on GitHub.
const MAIN_ENDPOINT: &str = "repos/{owner}/{repo}/commits/main";

/// The revision counted up to when `--ref` is not given.
const DEFAULT_REVISION: &str = "origin/main";

/// The exit code for an error, which a script can tell apart from "not ready" (1).
const ERROR: u8 = 2;

const USAGE: &str = "usage: cargo xtask release-ready [--ref <revision>] [--tag <alpha tag being released>]";

/// A pull request merged into `main`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub author: String,
    pub merge_commit: String,
}

/// An alpha tag and the object it points at: the commit, or the tag object of an annotated tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagRef {
    pub name: String,
    pub object: String,
}

/// The revision counted up to, the previous alpha tag, and the commits the count covers.
#[derive(Debug)]
struct History {
    revision: String,
    previous: Option<String>,
    commit_lines: String,
}

impl History {
    fn commit_ids(&self) -> HashSet<&str> {
        self.commit_lines.lines().collect()
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Options {
    /// The revision to count up to, or `None` for [`DEFAULT_REVISION`].
    revision: Option<String>,
    tag: Option<String>,
}

impl Options {
    fn revision(&self) -> &str {
        self.revision.as_deref().unwrap_or(DEFAULT_REVISION)
    }
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut revision = None;
    let mut tag = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let slot = match arg.as_str() {
            "--ref" => &mut revision,
            "--tag" => &mut tag,
            other => return Err(format!("unknown argument `{other}`\n{USAGE}")),
        };
        let value = it.next().filter(|v| !v.is_empty() && !v.starts_with('-')).ok_or_else(|| format!("{arg} needs a value\n{USAGE}"))?;
        if slot.replace(value.clone()).is_some() {
            return Err(format!("{arg} is given more than once\n{USAGE}"));
        }
    }
    if let Some(tag) = &tag
        && !is_alpha_tag(tag)
    {
        return Err(format!("`{tag}` is not an alpha tag like v0.1.0-alpha.1\n{USAGE}"));
    }
    Ok(Options { revision, tag })
}

/// Runs the command with `args`, the words after `release-ready`, and returns its exit code.
pub fn main(args: &[OsString]) -> ExitCode {
    if let [flag] = args
        && matches!(flag.to_str(), Some("-h" | "--help"))
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    match run(args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(ERROR)
        }
    }
}

fn run(args: &[OsString]) -> Result<bool, String> {
    let options = parse_args(&crate::text_args(args)?)?;
    let root = crate::root()?;
    let remote = tag_refs(&output(&root, "gh", &["api", "--paginate", TAGS_ENDPOINT, "--jq", TAGS_JQ])?)?;
    let history = history(&root, &options, &remote)?;
    if options.revision.is_none() {
        let github = output(&root, "gh", &["api", MAIN_ENDPOINT, "--jq", ".sha"])?;
        same_main(&history.revision, github.trim())?;
    }
    let lines = output(&root, "gh", &["api", "--paginate", PULLS_ENDPOINT, "--jq", PULLS_JQ])?;
    let merged = merged_in_range(parse_pull_requests(&lines)?, &history.commit_ids());
    let previous = history.previous.as_deref();
    print!("{}", report(&history.revision, previous, &merged));
    Ok(is_ready(previous, merged.len()))
}

/// An error unless `local`, the commit [`DEFAULT_REVISION`] points at, is `github`, the commit
/// `main` points at on GitHub.
fn same_main(local: &str, github: &str) -> Result<(), String> {
    if local.eq_ignore_ascii_case(github) {
        return Ok(());
    }
    Err(format!(
        "{DEFAULT_REVISION} is {local} in this clone but main is `{github}` on GitHub; run `git fetch origin`, or name a revision with --ref"
    ))
}

/// The standard output of `program args` run in `root`, which must exit successfully.
fn output(root: &Path, program: &str, args: &[&str]) -> Result<String, String> {
    let what = format!("{program} {}", args.join(" "));
    let out = command(root, program).args(args).output().map_err(|e| format!("{what}: could not start: {e}"))?;
    if !out.status.success() {
        return Err(format!("{what}: exited with {}: {}", out.status, String::from_utf8_lossy(&out.stderr).trim()));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("{what}: output is not UTF-8: {e}"))
}

/// The variables that name a repository, its index, its objects or its configuration file, which a
/// calling Git hook can set.
const GIT_LOCATION_VARIABLES: [&str; 8] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_CONFIG",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];

/// `program` run in `root`. Git reads the repository from `root`, not from the variables in
/// [`GIT_LOCATION_VARIABLES`].
fn command(root: &Path, program: &str) -> Command {
    let mut c = Command::new(program);
    c.current_dir(root);
    for variable in GIT_LOCATION_VARIABLES {
        c.env_remove(variable);
    }
    c
}

/// The commits the count covers, read from the Git repository at `root`. `remote` is the list of
/// alpha tags on GitHub.
fn history(root: &Path, options: &Options, remote: &[TagRef]) -> Result<History, String> {
    match output(root, "git", &["rev-parse", "--is-shallow-repository"])?.trim() {
        "false" => {}
        "true" => return Err("the clone is shallow, so it does not hold every commit; run `git fetch --unshallow` first".into()),
        other => return Err(format!("git rev-parse --is-shallow-repository printed `{other}`, so it is unknown whether the clone is shallow")),
    }
    let wanted = options.revision();
    let revision = output(root, "git", &["rev-parse", "--verify", &format!("{wanted}^{{commit}}")])
        .map_err(|e| format!("`{wanted}` is not a commit in this clone: {e}"))?
        .trim()
        .to_string();
    const FORMAT: &str = "--format=%(refname) %(objectname)";
    let local = tag_refs(&output(root, "git", &["for-each-ref", FORMAT, "refs/tags/v*"])?)?;
    let differ = differing_tags(&local, remote, options.tag.as_deref());
    if !differ.is_empty() {
        return Err(format!(
            "the alpha tags in this clone differ from the ones on GitHub: {}; run `git fetch --tags --force` and delete the tags that are only in this clone",
            differ.join(", ")
        ));
    }
    let merged = tag_refs(&output(root, "git", &["for-each-ref", &format!("--merged={revision}"), FORMAT, "refs/tags/v*"])?)?;
    let previous = previous_tag(&merged, options.tag.as_deref());
    let range = match &previous {
        Some(tag) => format!("refs/tags/{tag}..{revision}"),
        None => revision.clone(),
    };
    let commit_lines = output(root, "git", &["rev-list", &range])?;
    Ok(History { revision, previous, commit_lines })
}

/// Whether `count` merged pull requests are enough for an alpha release, given the previous alpha
/// tag. Before the first alpha tag no count is enough, because the first alpha also needs what
/// [`FIRST_ALPHA_NEEDS`] lists.
pub fn is_ready(previous: Option<&str>, count: usize) -> bool {
    previous.is_some() && count >= MIN_PULL_REQUESTS
}

/// What the report says the first alpha needs beyond the count.
const FIRST_ALPHA_NEEDS: &str =
    "the first alpha also needs its release signing identities, its update signing keys and the self-updater, which this command does not check\n";

/// Whether `tag` is an alpha tag: `v`, then a version whose prerelease part is `alpha.<n>`.
pub fn is_alpha_tag(tag: &str) -> bool {
    let Some(version) = tag.strip_prefix('v') else { return false };
    let alpha = version.split_once('-').and_then(|(_, pre)| pre.strip_prefix("alpha."));
    alpha.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) && version::validate(version).is_ok()
}

/// The alpha tags in `<ref> <object>` lines such as `refs/tags/v0.1.0-alpha.1 4f0c…`, in the
/// order given. Lines for other tags are left out; a line of another shape is an error.
pub fn tag_refs(lines: &str) -> Result<Vec<TagRef>, String> {
    lines
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            let parsed = line.split_once(' ').and_then(|(name, object)| Some((name.strip_prefix("refs/tags/")?, object)));
            match parsed {
                Some((name, _)) if !is_alpha_tag(name) => None,
                Some((name, object)) if !object.is_empty() && object.bytes().all(|b| b.is_ascii_hexdigit()) => {
                    Some(Ok(TagRef { name: name.to_string(), object: object.to_string() }))
                }
                _ => Some(Err(format!("unexpected tag line `{line}`"))),
            }
        })
        .collect()
}

/// Each alpha tag other than `current` that is in only one of `local` and `remote`, or that
/// points at another object in each, with what differs.
pub fn differing_tags(local: &[TagRef], remote: &[TagRef], current: Option<&str>) -> Vec<String> {
    let mut differ = Vec::new();
    for tag in remote.iter().filter(|t| Some(t.name.as_str()) != current) {
        match local.iter().find(|l| l.name == tag.name) {
            None => differ.push(format!("{} is not in this clone", tag.name)),
            Some(l) if l.object != tag.object => differ.push(format!("{} points at another object in this clone", tag.name)),
            Some(_) => {}
        }
    }
    for tag in local.iter().filter(|t| Some(t.name.as_str()) != current) {
        if !remote.iter().any(|r| r.name == tag.name) {
            differ.push(format!("{} is only in this clone", tag.name));
        }
    }
    differ
}

/// The highest tag in `tags` by [`alpha_order`], other than `current`.
pub fn previous_tag(tags: &[TagRef], current: Option<&str>) -> Option<String> {
    tags.iter().filter(|t| Some(t.name.as_str()) != current).max_by_key(|t| alpha_order(&t.name)).map(|t| t.name.clone())
}

/// The order of alpha tags: by major, minor and patch version, then by the alpha number, each
/// compared as a number, so `v0.10.0-alpha.1` is above `v0.9.0-alpha.1` and `v0.1.0-alpha.10` is
/// above `v0.1.0-alpha.9`. A number too large for `u64` sorts as `u64::MAX`.
pub fn alpha_order(tag: &str) -> [u64; 4] {
    let mut order = [0; 4];
    let numbers = tag.trim_start_matches('v').split(['.', '-']).filter(|part| *part != "alpha");
    for (slot, part) in order.iter_mut().zip(numbers) {
        *slot = part.parse().unwrap_or(u64::MAX);
    }
    order
}

/// The pull requests in the output of [`PULLS_JQ`]: one JSON object per line with `number`,
/// `title`, `author` and `merge_commit`.
pub fn parse_pull_requests(lines: &str) -> Result<Vec<PullRequest>, String> {
    lines
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let item: serde_json::Value = serde_json::from_str(line).map_err(|e| format!("gh api pulls: {e}: {line}"))?;
            let number = item["number"].as_u64().ok_or_else(|| format!("gh api pulls: no pull request number in {line}"))?;
            let title = item["title"].as_str().unwrap_or_default().to_string();
            let author = item["author"].as_str().unwrap_or_default().to_string();
            let merge_commit = item["merge_commit"].as_str().ok_or_else(|| format!("gh api pulls: #{number} has no merge commit"))?.to_string();
            Ok(PullRequest { number, title, author, merge_commit })
        })
        .collect()
}

/// The pull requests whose merge commit is in `commits`, once each, by number.
pub fn merged_in_range(prs: Vec<PullRequest>, commits: &HashSet<&str>) -> Vec<PullRequest> {
    let mut merged: Vec<PullRequest> = prs.into_iter().filter(|pr| commits.contains(pr.merge_commit.as_str())).collect();
    merged.sort_by_key(|pr| pr.number);
    merged.dedup_by_key(|pr| pr.number);
    merged
}

/// The count, one line for each pull request, and whether an alpha release is ready.
pub fn report(revision: &str, previous: Option<&str>, merged: &[PullRequest]) -> String {
    let count = merged.len();
    let noun = if count == 1 { "pull request" } else { "pull requests" };
    let since = previous.unwrap_or("the root commit");
    let short = revision.get(..12).unwrap_or(revision);
    let mut out = format!("{count} {noun} merged into main since {since}, up to {short} (an alpha needs {MIN_PULL_REQUESTS}):\n");
    out.push_str(&pull_request_list(merged));
    if count < MIN_PULL_REQUESTS {
        out.push_str(&format!("not ready for an alpha release: {} more needed\n", MIN_PULL_REQUESTS - count));
    } else if previous.is_none() {
        out.push_str("not ready for the first alpha release: the count is met\n");
    }
    if previous.is_none() {
        out.push_str(FIRST_ALPHA_NEEDS);
    }
    if is_ready(previous, count) {
        out.push_str("ready for an alpha release\n");
    }
    out
}

/// One ``- #N `title` by @author`` line for each pull request, with the title written by
/// [`code_span`].
pub fn pull_request_list(prs: &[PullRequest]) -> String {
    prs.iter()
        .map(|pr| {
            let mut line = format!("- #{}", pr.number);
            let title = code_span(&pr.title);
            if !title.is_empty() {
                line.push(' ');
                line.push_str(&title);
            }
            if !pr.author.is_empty() {
                line.push_str(" by @");
                line.push_str(&pr.author);
            }
            line.push('\n');
            line
        })
        .collect()
}

/// `text` as a Markdown code span on one line, so GitHub shows it as written: no emphasis, links,
/// HTML, entities, mentions or references. Each control character, line breaks included, and each
/// character that [`is_hidden`] matches becomes a space. The fence is one backtick longer than the
/// longest run of backticks in `text`, with a space inside each end when `text` starts or ends with
/// a backtick or a space. Text that is empty or only spaces gives an empty string.
pub fn code_span(text: &str) -> String {
    let text: String = text.chars().map(|c| if c.is_control() || is_hidden(c) { ' ' } else { c }).collect();
    if text.trim_matches(' ').is_empty() {
        return String::new();
    }
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest + 1);
    let pad = if text.starts_with(['`', ' ']) || text.ends_with(['`', ' ']) { " " } else { "" };
    format!("{fence}{pad}{text}{pad}{fence}")
}

/// Whether `c` reorders or hides the text around it: the bidirectional formatting characters
/// (U+061C, U+200E, U+200F, U+202A to U+202E, U+2066 to U+2069), the zero-width space U+200B, the
/// invisible operators U+2060 to U+2064 and the byte order mark U+FEFF. The zero-width joiner and
/// non-joiner are kept, because emoji sequences and several scripts use them.
pub fn is_hidden(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(number: u64, commit: &str) -> PullRequest {
        PullRequest { number, title: format!("Change {number}"), author: "someone".into(), merge_commit: commit.into() }
    }

    fn tag(name: &str, object: &str) -> TagRef {
        TagRef { name: name.into(), object: object.into() }
    }

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn set<'a>(list: &[&'a str]) -> HashSet<&'a str> {
        list.iter().copied().collect()
    }

    #[test]
    fn ready_at_fifty_and_above_after_the_first_alpha() {
        let previous = Some("v0.1.0-alpha.1");
        assert!(!is_ready(previous, 0));
        assert!(!is_ready(previous, MIN_PULL_REQUESTS - 1));
        assert!(is_ready(previous, MIN_PULL_REQUESTS));
        assert!(is_ready(previous, MIN_PULL_REQUESTS + 18));
        // Before the first alpha tag no count is enough.
        assert!(!is_ready(None, MIN_PULL_REQUESTS));
        assert!(!is_ready(None, MIN_PULL_REQUESTS + 18));
    }

    #[test]
    fn origin_main_must_match_main_on_github() {
        assert!(same_main("0123abcd", "0123abcd").is_ok());
        assert!(same_main("0123abcd", "0123ABCD").is_ok());
        let err = same_main("0123abcd", "4567ef01").unwrap_err();
        assert!(err.contains("origin/main is 0123abcd in this clone but main is `4567ef01` on GitHub; run `git fetch origin`"), "{err}");
        assert!(same_main("0123abcd", "").is_err());
    }

    #[test]
    fn an_alpha_tag_is_v_and_a_version_with_alpha_n() {
        for good in ["v0.1.0-alpha.1", "v0.10.2-alpha.37", "v1.0.0-alpha.0"] {
            assert!(is_alpha_tag(good), "{good}");
        }
        for bad in [
            "v0.1.0",
            "0.1.0-alpha.1",
            "v0.1.0-alpha",
            "v0.1.0-alpha.",
            "v0.1.0-alpha.01",
            "v0.1.0-alpha.1.2",
            "v0.1.0-beta.1",
            "v0.1-alpha.1",
            "v0.1.0-alpha.x",
            "",
        ] {
            assert!(!is_alpha_tag(bad), "{bad}");
        }
    }

    #[test]
    fn reads_alpha_tag_lines_and_rejects_other_shapes() {
        let lines = "refs/tags/v0.2.0-alpha.1 aa11\nrefs/tags/v0.2.0 bb22\n\nrefs/tags/v0.1.0-alpha.3 CC33\n";
        assert_eq!(tag_refs(lines).unwrap(), vec![tag("v0.2.0-alpha.1", "aa11"), tag("v0.1.0-alpha.3", "CC33")]);
        assert!(tag_refs("").unwrap().is_empty());
        assert!(tag_refs("refs/tags/v0.1.0-alpha.1").is_err());
        assert!(tag_refs("refs/tags/v0.1.0-alpha.1 not-hex").is_err());
        assert!(tag_refs("refs/heads/v0.1.0-alpha.1 aa11").is_err());
    }

    #[test]
    fn lists_the_alpha_tags_that_differ_from_github() {
        let remote = [tag("v0.1.0-alpha.2", "b"), tag("v0.1.0-alpha.1", "a")];
        assert!(differing_tags(&remote, &remote, None).is_empty());
        let local = [tag("v0.1.0-alpha.3", "c"), tag("v0.1.0-alpha.2", "x")];
        assert_eq!(
            differing_tags(&local, &remote, None),
            ["v0.1.0-alpha.2 points at another object in this clone", "v0.1.0-alpha.1 is not in this clone", "v0.1.0-alpha.3 is only in this clone"]
        );
        // The tag being released may be on one side only.
        assert!(differing_tags(&[tag("v0.1.0-alpha.3", "c")], &[], Some("v0.1.0-alpha.3")).is_empty());
        assert!(differing_tags(&[], &[tag("v0.1.0-alpha.3", "c")], Some("v0.1.0-alpha.3")).is_empty());
    }

    #[test]
    fn the_previous_tag_is_the_highest_version_other_than_the_one_being_released() {
        // In the order a name sort gives, which is not the version order.
        let tags = [tag("v0.1.0-alpha.10", "b"), tag("v0.1.0-alpha.9", "c"), tag("v0.10.0-alpha.1", "d"), tag("v0.9.0-alpha.2", "a")];
        assert_eq!(previous_tag(&tags, None).as_deref(), Some("v0.10.0-alpha.1"));
        assert_eq!(previous_tag(&tags, Some("v0.10.0-alpha.1")).as_deref(), Some("v0.9.0-alpha.2"));
        assert_eq!(previous_tag(&tags[..2], None).as_deref(), Some("v0.1.0-alpha.10"));
        assert_eq!(previous_tag(&tags[1..2], Some("v0.1.0-alpha.9")), None);
        assert_eq!(previous_tag(&[], None), None);
        assert!(alpha_order("v1.0.0-alpha.0") > alpha_order("v0.99.99-alpha.99"));
        assert!(alpha_order("v0.1.1-alpha.1") > alpha_order("v0.1.0-alpha.99"));
    }

    #[test]
    fn reads_one_pull_request_per_line() {
        // Two pages of `gh api --paginate --jq`, which print one object per line.
        let lines = "{\"number\":68,\"title\":\"xtask: a change\",\"author\":\"a\",\"merge_commit\":\"b116\"}\n\
                     {\"number\":67,\"title\":\"Docs: another\",\"author\":\"b\",\"merge_commit\":\"8bb5\"}\n\n\
                     {\"number\":3,\"title\":\"CI: x\",\"author\":null,\"merge_commit\":\"0460\"}\n";
        let prs = parse_pull_requests(lines).unwrap();
        assert_eq!(prs.iter().map(|p| p.number).collect::<Vec<_>>(), vec![68, 67, 3]);
        assert_eq!(prs[0], PullRequest { number: 68, title: "xtask: a change".into(), author: "a".into(), merge_commit: "b116".into() });
        assert_eq!(prs[2].author, "");
        assert!(parse_pull_requests("").unwrap().is_empty());
        assert!(parse_pull_requests(r#"{"number":1,"title":"x","author":"a","merge_commit":null}"#).is_err());
        assert!(parse_pull_requests(r#"{"title":"x"}"#).is_err());
        assert!(parse_pull_requests("not json").is_err());
    }

    #[test]
    fn counts_each_pull_request_merged_in_the_range_once() {
        let commits = set(&["d", "b", "x"]);
        // A pull request can appear on two pages when one closes while the pages are read.
        let prs = vec![pr(4, "d"), pr(3, "c"), pr(2, "b"), pr(4, "d"), pr(1, "a")];
        assert_eq!(merged_in_range(prs, &commits).iter().map(|p| p.number).collect::<Vec<_>>(), vec![2, 4]);
        assert!(merged_in_range(vec![pr(1, "a")], &HashSet::new()).is_empty());
    }

    #[test]
    fn the_report_gives_the_count_the_list_and_what_is_missing() {
        let revision = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            report(revision, None, &[pr(1, "a"), pr(2, "b")]),
            "2 pull requests merged into main since the root commit, up to 0123456789ab (an alpha needs 50):\n\
             - #1 `Change 1` by @someone\n- #2 `Change 2` by @someone\nnot ready for an alpha release: 48 more needed\n\
             the first alpha also needs its release signing identities, its update signing keys and the self-updater, which this command does not check\n"
        );
        assert_eq!(
            report(revision, Some("v0.1.0-alpha.1"), &[pr(7, "a")]),
            "1 pull request merged into main since v0.1.0-alpha.1, up to 0123456789ab (an alpha needs 50):\n\
             - #7 `Change 7` by @someone\nnot ready for an alpha release: 49 more needed\n"
        );
        let fifty: Vec<PullRequest> = (1..=50).map(|n| pr(n, "a")).collect();
        let ready = report(revision, Some("v0.1.0-alpha.1"), &fifty);
        assert!(ready.starts_with("50 pull requests merged"), "{ready}");
        assert!(ready.ends_with("- #50 `Change 50` by @someone\nready for an alpha release\n"), "{ready}");
        // Before the first alpha tag the count alone does not make it ready.
        let first = report(revision, None, &fifty);
        assert!(
            first.ends_with(
                "- #50 `Change 50` by @someone\nnot ready for the first alpha release: the count is met\n\
                 the first alpha also needs its release signing identities, its update signing keys and the self-updater, which this command does not check\n"
            ),
            "{first}"
        );
        assert!(!first.contains("ready for an alpha release"), "{first}");
    }

    #[test]
    fn code_span_holds_any_title() {
        assert_eq!(code_span("xtask: a change"), "`xtask: a change`");
        assert_eq!(code_span("<b>&amp; @someone #12 https://example.com</b>"), "`<b>&amp; @someone #12 https://example.com</b>`");
        // The fence is longer than any run of backticks inside, padded when an end is a backtick.
        assert_eq!(code_span("a `b` c"), "``a `b` c``");
        assert_eq!(code_span("``x``"), "``` ``x`` ```");
        assert_eq!(code_span("`"), "`` ` ``");
        assert_eq!(code_span(" lead"), "`  lead `");
        // Control characters, line breaks included, become spaces.
        assert_eq!(code_span("a\nb\r\nc\td\u{1b}[31m"), "`a b  c d [31m`");
        assert_eq!(code_span("\n## heading"), "`  ## heading `");
        // Characters that reorder or hide text become spaces; joiners stay.
        assert_eq!(code_span("fix\u{202E}txt.exe\u{202C} a\u{2066}b\u{2069}"), "` fix txt.exe  a b  `");
        assert_eq!(code_span("a\u{200B}b\u{200E}c\u{061C}d\u{2060}e\u{FEFF}f"), "`a b c d e f`");
        assert_eq!(code_span("\u{1F469}\u{200D}\u{1F4BB} \u{0645}\u{200C}\u{0646}"), "`\u{1F469}\u{200D}\u{1F4BB} \u{0645}\u{200C}\u{0646}`");
        assert_eq!(code_span("Übersicht: 日本語"), "`Übersicht: 日本語`");
        assert_eq!(code_span(""), "");
        assert_eq!(code_span(" \n "), "");
    }

    #[test]
    fn titles_are_plain_text_in_the_list() {
        let mut hostile = pr(7, "a");
        hostile.title = "<img src=x onerror=alert(1)> [link](https://example.com) **bold** `code` &amp; @someone\r\n## heading".into();
        assert_eq!(
            pull_request_list(&[hostile]),
            "- #7 ``<img src=x onerror=alert(1)> [link](https://example.com) **bold** `code` &amp; @someone  ## heading`` by @someone\n"
        );
        // An empty title leaves no empty code span, and a missing author no empty mention.
        let mut empty = pr(9, "c");
        empty.title = String::new();
        empty.author = String::new();
        assert_eq!(pull_request_list(&[empty]), "- #9\n");
    }

    #[test]
    fn arguments() {
        let o = parse_args(&words(&["--ref", "HEAD", "--tag", "v1.0.0-alpha.1"])).unwrap();
        assert_eq!(o, Options { revision: Some("HEAD".into()), tag: Some("v1.0.0-alpha.1".into()) });
        assert_eq!(o.revision(), "HEAD");
        let default = parse_args(&[]).unwrap();
        assert_eq!(default, Options { revision: None, tag: None });
        assert_eq!(default.revision(), "origin/main");
        for bad in [
            &["--ref"][..],
            &["--ref", ""],
            &["--ref", "--tag", "v1.0.0-alpha.1"],
            &["--ref", "a", "--ref", "b"],
            &["--tag", "v1.0.0"],
            &["--other"],
            &["HEAD"],
        ] {
            assert!(parse_args(&words(bad)).is_err(), "{bad:?}");
        }
    }

    /// A Git repository in a new temporary folder, with no hooks and no global configuration.
    struct Repo {
        dir: std::path::PathBuf,
    }

    impl Repo {
        fn new(name: &str) -> Repo {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
            let dir = std::env::temp_dir().join(format!("xtask-release-ready-{name}-{}-{nanos}", std::process::id()));
            std::fs::create_dir(&dir).unwrap();
            let repo = Repo { dir };
            repo.git(&["init", "--quiet", "--template=", "--initial-branch=main"]);
            repo
        }

        fn git(&self, args: &[&str]) -> String {
            let no_hooks = format!("core.hooksPath={}", self.dir.join("no-hooks").display());
            let mut c = command(&self.dir, "git");
            c.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1").args(["-c", &no_hooks]);
            for setting in ["user.name=t", "user.email=t@example.com", "commit.gpgsign=false", "tag.gpgsign=false"] {
                c.args(["-c", setting]);
            }
            let out = c.args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        }

        fn commit(&self, message: &str) -> String {
            self.git(&["commit", "--quiet", "--allow-empty", "-m", message]);
            self.git(&["rev-parse", "HEAD"])
        }

        fn tags(&self) -> Vec<TagRef> {
            tag_refs(&self.git(&["for-each-ref", "--format=%(refname) %(objectname)", "refs/tags/v*"])).unwrap()
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// A `file://` URL for `dir`, with forward slashes and three slashes before a Windows drive.
    fn file_url(dir: &Path) -> String {
        let path = dir.display().to_string().replace('\\', "/");
        if path.starts_with('/') { format!("file://{path}") } else { format!("file:///{path}") }
    }

    #[test]
    fn file_urls_have_forward_slashes() {
        assert_eq!(file_url(Path::new("/tmp/a b")), "file:///tmp/a b");
        assert_eq!(file_url(Path::new(r"C:\Users\t\AppData\Local\Temp\x")), "file:///C:/Users/t/AppData/Local/Temp/x");
    }

    fn options(revision: &str, tag: Option<&str>) -> Options {
        Options { revision: Some(revision.into()), tag: tag.map(str::to_string) }
    }

    #[test]
    fn counts_from_the_root_commit_until_the_first_alpha_tag() {
        let repo = Repo::new("history");
        let root = repo.commit("root");
        let second = repo.commit("second");
        let all = history(&repo.dir, &options("HEAD", None), &[]).unwrap();
        assert_eq!((all.revision.as_str(), all.previous.as_deref()), (second.as_str(), None));
        assert_eq!(all.commit_ids(), set(&[root.as_str(), second.as_str()]));

        // After an alpha tag on `second`, only the commits after it count.
        repo.git(&["tag", "v0.1.0-alpha.1"]);
        let third = repo.commit("third");
        let after = history(&repo.dir, &options("main", None), &repo.tags()).unwrap();
        assert_eq!(after.previous.as_deref(), Some("v0.1.0-alpha.1"));
        assert_eq!(after.commit_ids(), set(&[third.as_str()]));

        // The tag being released is not the previous one, even when it is on the counted commit.
        repo.git(&["tag", "-a", "-m", "alpha 2", "v0.1.0-alpha.2"]);
        let released = history(&repo.dir, &options("HEAD", Some("v0.1.0-alpha.2")), &repo.tags()).unwrap();
        assert_eq!(released.previous.as_deref(), Some("v0.1.0-alpha.1"));
        assert_eq!(released.commit_ids(), set(&[third.as_str()]));
        // Of two alpha tags in the history, the higher one is the previous tag.
        let next = history(&repo.dir, &options("HEAD", None), &repo.tags()).unwrap();
        assert_eq!(next.previous.as_deref(), Some("v0.1.0-alpha.2"));
        assert!(next.commit_ids().is_empty());

        // An alpha tag on another branch is not an ancestor of main.
        repo.git(&["switch", "--quiet", "-c", "other", &root]);
        repo.commit("other");
        repo.git(&["tag", "v0.10.0-alpha.1"]);
        repo.git(&["switch", "--quiet", "main"]);
        let tags = repo.tags();
        assert_eq!(history(&repo.dir, &options("main", Some("v0.1.0-alpha.2")), &tags).unwrap().previous.as_deref(), Some("v0.1.0-alpha.1"));
        assert_eq!(history(&repo.dir, &options("other", None), &tags).unwrap().previous.as_deref(), Some("v0.10.0-alpha.1"));
        // A branch named like a tag does not change which commits count.
        repo.git(&["branch", "v0.1.0-alpha.1", &root]);
        assert_eq!(history(&repo.dir, &options("main", Some("v0.1.0-alpha.2")), &tags).unwrap().commit_ids(), set(&[third.as_str()]));

        // alpha.10 is above alpha.9, though it sorts below it by name.
        repo.commit("fourth");
        repo.git(&["tag", "v0.1.0-alpha.9"]);
        repo.commit("fifth");
        repo.git(&["tag", "v0.1.0-alpha.10"]);
        let sixth = repo.commit("sixth");
        let tens = history(&repo.dir, &options("main", None), &repo.tags()).unwrap();
        assert_eq!(tens.previous.as_deref(), Some("v0.1.0-alpha.10"));
        assert_eq!(tens.commit_ids(), set(&[sixth.as_str()]));

        // A revision that is not a commit is an error.
        let err = history(&repo.dir, &options("no-such-branch", None), &tags).unwrap_err();
        assert!(err.contains("`no-such-branch` is not a commit"), "{err}");
    }

    #[test]
    fn stops_when_the_tags_differ_from_github_or_the_clone_is_shallow() {
        let repo = Repo::new("checks");
        repo.commit("root");
        repo.git(&["tag", "v0.1.0-alpha.1"]);
        let local = repo.tags();
        let moved = vec![tag("v0.1.0-alpha.1", "0000000000000000000000000000000000000000")];
        let err = history(&repo.dir, &options("HEAD", None), &moved).unwrap_err();
        assert!(err.contains("v0.1.0-alpha.1 points at another object in this clone"), "{err}");
        let err = history(&repo.dir, &options("HEAD", None), &[]).unwrap_err();
        assert!(err.contains("v0.1.0-alpha.1 is only in this clone"), "{err}");
        let mut remote = local.clone();
        remote.push(tag("v0.1.0-alpha.2", "1111111111111111111111111111111111111111"));
        let err = history(&repo.dir, &options("HEAD", None), &remote).unwrap_err();
        assert!(err.contains("v0.1.0-alpha.2 is not in this clone"), "{err}");
        assert!(history(&repo.dir, &options("HEAD", None), &local).is_ok());

        repo.commit("second");
        let shallow = Repo::new("shallow");
        let url = file_url(&repo.dir);
        shallow.git(&["fetch", "--quiet", "--depth", "1", &url, "main"]);
        let err = history(&shallow.dir, &options("FETCH_HEAD", None), &[]).unwrap_err();
        assert!(err.contains("run `git fetch --unshallow` first"), "{err}");
    }
}
