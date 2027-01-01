use craft_project_id::{
    AbsPath, DotGit, GitDirError, GitDirKind, GitDirs, MAX_GITFILE_BYTES, PathStyle, WorktreeFiles, WorktreeLink, git_dir_path, locate,
    parse_gitfile, worktree_link,
};

#[cfg(test)]
fn posix(text: &str) -> AbsPath {
    AbsPath::parse(text, PathStyle::Posix).unwrap()
}

#[cfg(test)]
fn windows(text: &str) -> AbsPath {
    AbsPath::parse(text, PathStyle::Windows).unwrap()
}

/// The folder's Git directories when no path leads through a link.
#[cfg(test)]
fn located(work_tree: &AbsPath, dot_git: DotGit<'_>, files: WorktreeFiles<'_>) -> Result<GitDirs, GitDirError> {
    let git_dir = git_dir_path(work_tree, dot_git)?;
    locate(work_tree, &git_dir, worktree_link(&git_dir, files)?.as_ref())
}

#[cfg(test)]
fn files<'a>(commondir: &'a [u8], gitdir: &'a [u8]) -> WorktreeFiles<'a> {
    WorktreeFiles { commondir: Some(commondir), gitdir: Some(gitdir) }
}

#[test]
fn a_worktree_shares_its_clones_common_directory() {
    let clone = located(&posix("/src/app"), DotGit::Directory, WorktreeFiles::default()).unwrap();
    assert_eq!(clone.kind(), GitDirKind::Main);

    let fix = posix("/src/app-fix");
    let absolute = located(&fix, DotGit::File(b"gitdir: /src/app/.git/worktrees/app-fix\n"), files(b"../..\n", b"/src/app-fix/.git\n")).unwrap();
    let relative = located(&fix, DotGit::File(b"gitdir: ../app/.git/worktrees/app-fix"), files(b"../..", b"../../../../app-fix/.git")).unwrap();
    for worktree in [&absolute, &relative] {
        assert!(worktree.is_linked_worktree());
        assert_eq!(worktree.common_dir(), clone.common_dir());
        assert_ne!(worktree.git_dir(), clone.git_dir());
    }

    // A different clone of the same project has a different common directory.
    let other = located(&posix("/src/app-2"), DotGit::Directory, WorktreeFiles::default()).unwrap();
    assert_ne!(other.common_dir(), clone.common_dir());
}

#[test]
fn a_windows_worktree_file_with_forward_slashes_and_crlf() {
    let clone = located(&windows(r"C:\src\app"), DotGit::Directory, WorktreeFiles::default()).unwrap();
    let worktree = located(
        &windows(r"\\?\C:\src\app-fix"),
        DotGit::File(b"gitdir: C:/src/app/.git/worktrees/app-fix\r\n"),
        files(b"../..\r\n", b"c:/src/app-fix/.git\r\n"),
    )
    .unwrap();
    assert!(worktree.is_linked_worktree());
    assert_eq!(worktree.common_dir(), clone.common_dir());
}

#[test]
fn windows_folders_that_differ_in_letter_case_are_not_one_worktree() {
    let upper = windows(r"C:\src\FIX");
    let fix = DotGit::File(b"gitdir: C:/src/app/.git/worktrees/fix\n");
    assert_eq!(located(&upper, fix, files(b"../..\n", b"C:/src/fix/.git\n")), Err(GitDirError::NotLinkedBack));
    assert_eq!(located(&upper, fix, files(b"C:/src/APP/.git\n", b"C:/src/FIX/.git\n")), Err(GitDirError::NotInWorktrees));
    let dirs = locate(&upper, &windows(r"C:\src\fix\.git"), None).unwrap();
    assert_eq!(dirs.kind(), GitDirKind::Separate);
}

#[test]
fn worktrees_of_a_bare_clone_and_of_a_submodule_are_linked_worktrees() {
    for (work_tree, git_dir, common) in [
        ("/src/fix", "/src/app.git/worktrees/fix", "/src/app.git"),
        ("/src/lib-fix", "/src/app/.git/modules/lib/worktrees/lib-fix", "/src/app/.git/modules/lib"),
    ] {
        let dot_git = format!("gitdir: {git_dir}\n");
        let back = format!("{work_tree}/.git\n");
        let dirs = located(&posix(work_tree), DotGit::File(dot_git.as_bytes()), files(b"../..\n", back.as_bytes())).unwrap();
        assert!(dirs.is_linked_worktree());
        assert_eq!(dirs.common_dir(), &posix(common));
    }
}

#[test]
fn a_worktree_recorded_through_a_link_is_located_by_its_canonical_paths() {
    // `/home` became a link to `/data/home` after Git wrote the files.
    let fix = posix("/data/home/dev/fix");
    let git_dir = posix("/data/home/dev/app/.git/worktrees/fix");
    let written = worktree_link(&git_dir, files(b"../..\n", b"/home/dev/fix/.git\n")).unwrap().unwrap();
    assert_eq!(locate(&fix, &git_dir, Some(&written)), Err(GitDirError::NotLinkedBack));
    let canonical = WorktreeLink { work_tree: posix("/data/home/dev/fix"), ..written };
    let dirs = locate(&fix, &git_dir, Some(&canonical)).unwrap();
    assert!(dirs.is_linked_worktree());
    assert_eq!(dirs.common_dir(), &posix("/data/home/dev/app/.git"));
}

#[test]
fn a_submodule_is_not_a_linked_worktree() {
    let dot_git = DotGit::File(b"gitdir: ../../.git/modules/vendor/lib\n");
    let sub = located(&posix("/src/app/vendor/lib"), dot_git, WorktreeFiles::default()).unwrap();
    assert_eq!(sub.kind(), GitDirKind::Separate);
    assert!(!sub.is_linked_worktree());
    assert!(sub.git_dir().starts_with(&posix("/src/app/.git")));
}

#[test]
fn a_folder_that_names_another_clones_directory_is_not_its_main_folder() {
    let clone = located(&posix("/src/app"), DotGit::Directory, WorktreeFiles::default()).unwrap();
    let other = posix("/tmp/other");
    let named = located(&other, DotGit::File(b"gitdir: /src/app/.git\n"), WorktreeFiles::default()).unwrap();
    // A `.git` that is a link to the other clone's directory gives the same canonical path.
    let linked = locate(&other, clone.git_dir(), None).unwrap();
    for dirs in [named, linked] {
        assert_eq!(dirs.kind(), GitDirKind::Separate);
        assert_ne!(dirs, clone);
    }
}

#[test]
fn a_common_directory_that_does_not_hold_the_worktree_is_refused() {
    let other = posix("/tmp/other");
    let back = b"/tmp/other/.git\n";
    for (dot_git, commondir) in [
        // Another clone's directory, named from the folder's own files.
        (DotGit::Directory, b"/src/app/.git\n".as_slice()),
        (DotGit::Directory, b"../../../src/app/.git\n"),
        (DotGit::File(b"gitdir: repo/worktrees/x\n"), b"/src/app/.git\n"),
        // Directories of the same clone that are not directly under `worktrees`.
        (DotGit::File(b"gitdir: /src/app/.git/worktrees\n"), b"..\n"),
        (DotGit::File(b"gitdir: /src/app/.git/worktrees/x/y\n"), b"../../..\n"),
        (DotGit::File(b"gitdir: /src/app/.git/modules/x\n"), b"../..\n"),
        (DotGit::File(b"gitdir: /src/app/.git\n"), b".\n"),
    ] {
        assert_eq!(located(&other, dot_git, files(commondir, back)), Err(GitDirError::NotInWorktrees), "{dot_git:?}");
    }
}

#[test]
fn a_worktree_that_does_not_name_the_folder_in_return_is_refused() {
    let dot_git = DotGit::File(b"gitdir: /src/app/.git/worktrees/fix\n");
    let other = posix("/tmp/other");
    for back in [b"/src/fix/.git\n".as_slice(), b"../../../../fix/.git\n", b"/tmp/other\n", b"/tmp/other/.git/x\n"] {
        assert_eq!(located(&other, dot_git, files(b"../..\n", back)), Err(GitDirError::NotLinkedBack));
    }
    // Another file in the folder, also when it differs from `.git` in letter case alone.
    assert_eq!(located(&other, dot_git, files(b"../..\n", b"/tmp/other/HEAD\n")), Err(GitDirError::NotLinkedBack));
    // A path that can name a folder only, while a worktree's `.git` is a file.
    for back in [b"/tmp/other/.git/\n".as_slice(), b"/tmp/other/.git/.\n"] {
        assert_eq!(located(&other, dot_git, files(b"../..\n", back)), Err(GitDirError::NotLinkedBack));
    }
    let fix = DotGit::File(b"gitdir: C:/src/app/.git/worktrees/fix\n");
    assert_eq!(located(&windows(r"C:\src\fix"), fix, files(b"../..\n", b"C:/src/fix/.GIT\n")), Err(GitDirError::NotLinkedBack));
    assert!(located(&windows(r"C:\src\fix"), fix, files(b"../..\n", b"C:/src/fix/.git.\n")).unwrap().is_linked_worktree());
    // A share named `.git` is a root folder with no folder above it.
    assert_eq!(located(&windows(r"\\srv\.git"), fix, files(b"../..\n", b"//srv/.git\n")), Err(GitDirError::NotLinkedBack));
    let no_back_link = WorktreeFiles { commondir: Some(b"../..\n"), gitdir: None };
    assert_eq!(located(&other, dot_git, no_back_link), Err(GitDirError::NotLinkedBack));
}

#[test]
fn a_parent_step_after_a_name_is_refused_in_every_file() {
    let fix = posix("/src/fix");
    let linked = DotGit::File(b"gitdir: /src/app/.git/worktrees/fix\n");
    let refused = Err(GitDirError::ParentAfterName);
    for dot_git in [b"gitdir: /src/link/../app/.git\n".as_slice(), b"gitdir: link/../../app/.git\n", b"gitdir: ../link/./../app/.git\n"] {
        assert_eq!(git_dir_path(&fix, DotGit::File(dot_git)), Err(GitDirError::ParentAfterName));
    }
    assert_eq!(git_dir_path(&windows(r"C:\src\fix"), DotGit::File(br"gitdir: ..\link\..\app\.git")), Err(GitDirError::ParentAfterName));
    assert_eq!(located(&fix, linked, files(b"../../link/..\n", b"/src/fix/.git\n")), refused);
    assert_eq!(located(&fix, linked, files(b"../..\n", b"/src/link/../fix/.git\n")), refused);
}

#[test]
fn only_line_ends_come_off_the_path_in_a_git_file() {
    let work = posix("/repos/admin-wt");
    let spaced = git_dir_path(&work, DotGit::File(b"gitdir: /repos/admin \r\n")).unwrap();
    assert_ne!(spaced, posix("/repos/admin"));
    assert_eq!(spaced.to_string(), "/repos/admin ");
    let dot_git = DotGit::File(b"gitdir: /repos/a /worktrees/w\n");
    let common = located(&work, dot_git, files(b"/repos/a \n", b"/repos/admin-wt/.git\n")).unwrap();
    assert_eq!(common.common_dir().to_string(), "/repos/a ");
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
    assert!(matches!(git_dir_path(&root, DotGit::File(b"gitdir: a\0b")), Err(GitDirError::Path(_))));
    let linked = DotGit::File(b"gitdir: /src/main/.git/worktrees/app\n");
    assert_eq!(located(&root, linked, files(b"\n", b"/src/app/.git")), Err(GitDirError::Empty));
    assert_eq!(located(&root, linked, files(b"../..", &big)), Err(GitDirError::TooLarge));
}
