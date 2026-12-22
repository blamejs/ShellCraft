//! Every parser in the crate, run on damaged copies of valid input.

use craft_project_id::{AbsPath, CommitId, DotGit, PathStyle, RelPath, locate, normalize_remote, parse_gitfile};
use craft_testkit::hostile::{HammerConfig, hammer};

#[test]
fn remote_urls() {
    for seed in ["https://user:pw@Example.com:8443/team/app.git", "git@[2001:db8::1]:~alice/app.git", "ssh://git@host/~/a/b/"] {
        hammer(&HammerConfig::new("remote url", 2_000), seed.as_bytes(), |data| {
            if let Ok(url) = normalize_remote(&String::from_utf8_lossy(data)) {
                assert!(!url.host().is_empty() && !url.path().is_empty());
            }
        });
    }
}

#[test]
fn absolute_paths() {
    for (seed, style) in [
        ("/home/dev/src/../app/./x", PathStyle::Posix),
        (r"C:\Work\App\..\x", PathStyle::Windows),
        (r"\\?\UNC\server\share\a\b", PathStyle::Windows),
        ("//server/share/a", PathStyle::Windows),
    ] {
        hammer(&HammerConfig::new("absolute path", 2_000), seed.as_bytes(), move |data| {
            if let Ok(path) = AbsPath::parse(&String::from_utf8_lossy(data), style) {
                assert_eq!(AbsPath::parse(&path.to_string(), style).ok(), Some(path));
            }
        });
    }
}

#[test]
fn relative_paths() {
    hammer(&HammerConfig::new("relative path", 2_000), b"docs/./a/../guide.md", |data| {
        if let Ok(rel) = RelPath::parse(&String::from_utf8_lossy(data)) {
            assert_eq!(RelPath::parse(&rel.to_string()).ok(), Some(rel.clone()));
            for root in ["/r", r"C:\r"] {
                let style = if root.starts_with('/') { PathStyle::Posix } else { PathStyle::Windows };
                if let Ok(root) = AbsPath::parse(root, style)
                    && let Ok(joined) = root.join(&rel)
                {
                    assert_eq!(joined.relative_to(&root), Some(rel.clone()));
                }
            }
        }
    });
}

#[test]
fn git_files() {
    hammer(&HammerConfig::new("git file", 2_000), b"gitdir: ../app/.git/worktrees/x\r\n", |data| {
        let _ = parse_gitfile(data);
        if let Ok(root) = AbsPath::parse("/src/x", PathStyle::Posix) {
            let _ = locate(&root, DotGit::File(data), Some(data));
        }
    });
}

#[test]
fn commondir_files() {
    hammer(&HammerConfig::new("commondir file", 2_000), b"../..\r\n", |data| {
        if let Ok(root) = AbsPath::parse("/src/x", PathStyle::Posix)
            && let Ok(dirs) = locate(&root, DotGit::Directory, Some(data))
        {
            assert_eq!(Ok(dirs.git_dir()), root.resolve(".git").as_ref());
        }
    });
}

#[test]
fn commit_ids() {
    hammer(&HammerConfig::new("commit id", 2_000), b"0123456789abcdef0123456789abcdef01234567", |data| {
        if let Ok(id) = CommitId::parse_hex(&String::from_utf8_lossy(data)) {
            assert_eq!(CommitId::parse_hex(&id.to_string()).ok(), Some(id));
        }
    });
}
