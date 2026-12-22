#![no_main]

use craft_project_id::{AbsPath, CommitId, DotGit, GitDirError, GitDirs, PathStyle, RelPath, WorktreeFiles, git_dir_path, locate, worktree_link};
use libfuzzer_sys::fuzz_target;

fn located(work_tree: &AbsPath, git_dir: &AbsPath, files: WorktreeFiles<'_>) -> Result<GitDirs, GitDirError> {
    locate(work_tree, git_dir, worktree_link(git_dir, files)?.as_ref())
}

// Absolute and relative paths read back as themselves, a relative path joined to a root is
// relative to that root again, and the readers of the `.git`, `commondir` and `gitdir` files never
// fail other than with an error.
// Commit ids read back from their displayed hexadecimal form for both text and raw byte input.
fuzz_target!(|data: &[u8]| {
    if let Ok(id) = CommitId::from_bytes(data) {
        assert_eq!(CommitId::parse_hex(&id.to_string()).ok(), Some(id));
    }
    // Any bytes reach the `.git`, `commondir` and `gitdir` files, each with the others as Git writes
    // them. A folder is a linked worktree only of the clone whose `worktrees` directory holds it.
    for (root, main, style) in [("/src/x", "/src/app/.git", PathStyle::Posix), (r"C:\src\x", r"C:\src\app\.git", PathStyle::Windows)] {
        let (Ok(root), Ok(main)) = (AbsPath::parse(root, style), AbsPath::parse(main, style)) else { return };
        let (Ok(own), Ok(linked)) = (root.resolve(".git"), main.resolve("worktrees/x")) else { return };
        let as_git_writes = WorktreeFiles { commondir: Some(b"../.."), gitdir: Some(b"../../../../x/.git") };
        for files in [WorktreeFiles::default(), as_git_writes, WorktreeFiles { commondir: Some(data), gitdir: Some(data) }] {
            if let Ok(git_dir) = git_dir_path(&root, DotGit::File(data))
                && let Ok(dirs) = located(&root, &git_dir, files)
            {
                assert_eq!(dirs.is_linked_worktree(), files.commondir.is_some());
                assert!(dirs.git_dir().starts_with(dirs.common_dir()));
            }
        }
        assert!(located(&root, &own, WorktreeFiles { commondir: Some(data), gitdir: Some(b"../.git") }).is_err());
        for files in [WorktreeFiles { commondir: Some(data), ..as_git_writes }, WorktreeFiles { gitdir: Some(data), ..as_git_writes }] {
            if let Ok(dirs) = located(&root, &linked, files) {
                assert!(dirs.is_linked_worktree());
                assert_eq!(dirs.common_dir(), &main);
            }
        }
    }
    let Ok(text) = std::str::from_utf8(data) else { return };
    if let Ok(id) = CommitId::parse_hex(text) {
        assert_eq!(CommitId::parse_hex(&id.to_string()).ok(), Some(id));
    }
    for style in [PathStyle::Posix, PathStyle::Windows] {
        if let Ok(path) = AbsPath::parse(text, style) {
            assert_eq!(AbsPath::parse(&path.to_string(), style).ok(), Some(path));
        }
    }
    if let Ok(rel) = RelPath::parse(text) {
        assert_eq!(RelPath::parse(&rel.to_string()).ok(), Some(rel.clone()));
        for (root, style) in [("/r", PathStyle::Posix), (r"C:\r", PathStyle::Windows)] {
            if let Ok(root) = AbsPath::parse(root, style)
                && let Ok(joined) = root.join(&rel)
            {
                assert_eq!(joined.relative_to(&root), Some(rel.clone()));
            }
        }
    }
});
