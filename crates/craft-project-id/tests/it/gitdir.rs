use craft_project_id::{AbsPath, DotGit, GitDirError, MAX_GITFILE_BYTES, PathStyle, locate, parse_gitfile};

#[cfg(test)]
fn posix(text: &str) -> AbsPath {
    AbsPath::parse(text, PathStyle::Posix).unwrap()
}

#[cfg(test)]
fn windows(text: &str) -> AbsPath {
    AbsPath::parse(text, PathStyle::Windows).unwrap()
}

#[test]
fn a_worktree_shares_its_clones_common_directory() {
    let clone = locate(&posix("/src/app"), DotGit::Directory, None).unwrap();
    assert!(!clone.is_linked_worktree());

    let absolute = locate(&posix("/src/app-fix"), DotGit::File(b"gitdir: /src/app/.git/worktrees/app-fix\n"), Some(b"../..\n")).unwrap();
    let relative = locate(&posix("/src/app-fix"), DotGit::File(b"gitdir: ../app/.git/worktrees/app-fix"), Some(b"../..")).unwrap();
    for worktree in [&absolute, &relative] {
        assert!(worktree.is_linked_worktree());
        assert_eq!(worktree.common_dir(), clone.common_dir());
        assert_ne!(worktree.git_dir(), clone.git_dir());
    }

    // A different clone of the same project has a different common directory.
    let other = locate(&posix("/src/app-2"), DotGit::Directory, None).unwrap();
    assert_ne!(other.common_dir(), clone.common_dir());
}

#[test]
fn a_windows_worktree_file_with_forward_slashes_and_crlf() {
    let clone = locate(&windows(r"C:\src\app"), DotGit::Directory, None).unwrap();
    let worktree = locate(&windows(r"c:\SRC\app-fix"), DotGit::File(b"gitdir: C:/src/app/.git/worktrees/app-fix\r\n"), Some(b"../..\r\n")).unwrap();
    assert!(worktree.is_linked_worktree());
    assert_eq!(worktree.common_dir(), clone.common_dir());
}

#[test]
fn a_submodule_is_not_a_linked_worktree() {
    let sub = locate(&posix("/src/app/vendor/lib"), DotGit::File(b"gitdir: ../../.git/modules/vendor/lib\n"), None).unwrap();
    assert!(!sub.is_linked_worktree());
    assert!(sub.git_dir().starts_with(&posix("/src/app/.git")));
}

#[test]
fn only_line_ends_come_off_the_path_in_a_git_file() {
    let work = posix("/repos/admin-wt");
    let spaced = locate(&work, DotGit::File(b"gitdir: /repos/admin \r\n"), None).unwrap();
    assert_ne!(spaced.git_dir(), &posix("/repos/admin"));
    assert_eq!(spaced.git_dir().to_string(), "/repos/admin ");
    let common = locate(&work, DotGit::File(b"gitdir: /repos/a/.git/worktrees/w\n"), Some(b"../../x \n")).unwrap();
    assert_eq!(common.common_dir().to_string(), "/repos/a/.git/x ");
}

#[test]
fn files_that_are_not_git_files_are_refused() {
    assert_eq!(parse_gitfile(b"gitdir /x"), Err(GitDirError::NotGitFile));
    assert_eq!(parse_gitfile(b"gitdir: \n"), Err(GitDirError::Empty));
    assert_eq!(parse_gitfile(b"gitdir: \xff"), Err(GitDirError::NotText));
    let mut big = b"gitdir: /".to_vec();
    big.resize(MAX_GITFILE_BYTES + 1, b'a');
    assert_eq!(parse_gitfile(&big), Err(GitDirError::TooLarge));
    let root = posix("/src/app");
    assert!(matches!(locate(&root, DotGit::Directory, Some(b"\n")), Err(GitDirError::Empty)));
    assert!(matches!(locate(&root, DotGit::File(b"gitdir: a\0b"), None), Err(GitDirError::Path(_))));
}
