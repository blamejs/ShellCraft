//! Every parser in the crate, run on damaged copies of valid input.

use craft_project_id::{
    AbsPath, CommitId, DotGit, PathStyle, RelPath, WorktreeFiles, git_dir_path, locate, normalize_remote, parse_gitfile, worktree_link,
};
use craft_testkit::hostile::{HammerConfig, hammer};

use crate::git_host::git_host;

#[test]
fn remote_urls() {
    for seed in [
        "https://user:pw@Example.com:8443/team/app.git",
        "git@[2001:db8::1]:~alice/app.git",
        "ssh://git@host/~/a/b/",
        "ssh://[2001:db8::1]:22/a@[b/c",
        "ssh://git@[one.example]@two.example/a@[three.example]/b",
        "git@[one.example]@two.example:a@[three.example]:b",
    ] {
        hammer(&HammerConfig::new("remote url", 2_000), seed.as_bytes(), |data| {
            let text = String::from_utf8_lossy(data);
            if let Ok(url) = normalize_remote(&text) {
                assert!(!url.host().is_empty() && !url.path().is_empty());
                if let Some(host) = git_host(&text) {
                    assert_eq!(url.host(), host, "{text}");
                }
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
        for (root, style) in [("/src/x", PathStyle::Posix), (r"C:\src\x", PathStyle::Windows)] {
            if let Ok(root) = AbsPath::parse(root, style)
                && let Ok(git_dir) = git_dir_path(&root, DotGit::File(data))
                && let Ok(dirs) = locate(&root, &git_dir, None)
            {
                assert_eq!(dirs.common_dir(), &git_dir);
                assert!(!dirs.is_linked_worktree());
            }
        }
    });
}

#[test]
fn worktree_files() {
    for (seed, is_commondir) in [(b"../..\r\n".as_slice(), true), (b"/src/x/.git\n", false), (b"../../../../x/.git\n", false)] {
        hammer(&HammerConfig::new("worktree file", 2_000), seed, move |data| {
            let root = AbsPath::parse("/src/x", PathStyle::Posix).unwrap();
            let git_dir = AbsPath::parse("/src/app/.git/worktrees/x", PathStyle::Posix).unwrap();
            let files = if is_commondir {
                WorktreeFiles { commondir: Some(data), gitdir: Some(b"/src/x/.git") }
            } else {
                WorktreeFiles { commondir: Some(b"../.."), gitdir: Some(data) }
            };
            if let Ok(link) = worktree_link(&git_dir, files)
                && let Ok(dirs) = locate(&root, &git_dir, link.as_ref())
            {
                assert!(dirs.is_linked_worktree());
                assert_eq!(dirs.common_dir().to_string(), "/src/app/.git");
            }
        });
    }
}

#[test]
fn commit_ids() {
    hammer(&HammerConfig::new("commit id", 2_000), b"0123456789abcdef0123456789abcdef01234567", |data| {
        if let Ok(id) = CommitId::parse_hex(&String::from_utf8_lossy(data)) {
            assert_eq!(CommitId::parse_hex(&id.to_string()).ok(), Some(id));
        }
    });
}
