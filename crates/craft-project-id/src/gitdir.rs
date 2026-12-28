//! A folder's Git directory and common Git directory, from its `.git` entry.

use std::fmt;

use crate::path::{AbsPath, PathError};

/// The largest `.git`, `commondir` or `gitdir` file [`git_dir_path`] and [`worktree_link`] read, in
/// bytes.
pub const MAX_GITFILE_BYTES: usize = 8 * 1024;

/// What a folder's `.git` entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DotGit<'a> {
    /// A directory: the folder is a main clone's working tree.
    Directory,
    /// A file, with its contents: the folder is a linked worktree, a submodule or a clone whose Git
    /// directory is elsewhere, and the file names its Git directory in a `gitdir: <path>` line.
    File(&'a [u8]),
}

/// The contents of the two files that Git writes in the Git directory of a linked worktree, or
/// `None` for each one that does not exist.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorktreeFiles<'a> {
    /// `commondir`, which names the common Git directory.
    pub commondir: Option<&'a [u8]>,
    /// `gitdir`, which names the worktree's `.git` file.
    pub gitdir: Option<&'a [u8]>,
}

/// The two paths that attach a linked worktree to its main clone, from [`worktree_link`].
///
/// Canonicalize both before passing them to [`locate`]. A path that does not exist belongs to no
/// linked worktree.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WorktreeLink {
    /// The common Git directory, which the `commondir` file names.
    pub common_dir: AbsPath,
    /// The worktree's folder, which holds the `.git` file that the `gitdir` file names. It is the
    /// folder and not the file that must be canonicalized: a `.git` that is a link to another
    /// worktree's `.git` file has that file's canonical path.
    pub work_tree: AbsPath,
}

/// How a folder is attached to its Git directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GitDirKind {
    /// The Git directory is the folder's own `.git` directory.
    Main,
    /// The folder is a linked worktree. Its Git directory is directly under the `worktrees`
    /// directory of the common one, and the `gitdir` file there names this folder's `.git`.
    LinkedWorktree,
    /// The Git directory is elsewhere and has no `commondir` file, as for a submodule, a clone made
    /// with `--separate-git-dir` or a `.git` that is a link. Only the folder's own `.git` entry
    /// names the Git directory, and any folder can name any directory, so this is not checked.
    Separate,
}

/// A folder's Git directory and its common Git directory.
///
/// A linked worktree has a Git directory of its own (`<common>/worktrees/<name>`) and shares the
/// common directory with its main clone. Use the common directory for clone-shared cache data.
/// When effective remote configuration can differ, use the individual Git directory for the
/// remote set and any identity derived from it. For
/// [`GitDirKind::Separate`], add the folder to the key, since the crate cannot check that the Git
/// directory belongs to the folder. Use the paths' text (`to_string`) as the key: [`AbsPath`]
/// compares Windows paths without letter case, and two folders in a case-sensitive Windows folder
/// can differ in case alone.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GitDirs {
    git_dir: AbsPath,
    common_dir: AbsPath,
    kind: GitDirKind,
}

impl GitDirs {
    /// The folder's own Git directory.
    pub fn git_dir(&self) -> &AbsPath {
        &self.git_dir
    }

    /// The common Git directory, which holds the objects, the refs and the configuration.
    pub fn common_dir(&self) -> &AbsPath {
        &self.common_dir
    }

    /// How the folder is attached to its Git directory.
    pub fn kind(&self) -> GitDirKind {
        self.kind
    }

    /// Whether the folder is a linked worktree that its Git directory names in return.
    pub fn is_linked_worktree(&self) -> bool {
        self.kind == GitDirKind::LinkedWorktree
    }
}

/// Why [`git_dir_path`], [`worktree_link`], [`locate`] or [`parse_gitfile`] did not accept its input.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GitDirError {
    /// The file is larger than [`MAX_GITFILE_BYTES`].
    TooLarge,
    /// The file is not UTF-8 text.
    NotText,
    /// The `.git` file does not start with `gitdir: `.
    NotGitFile,
    /// The file names no path.
    Empty,
    /// The path in the file holds a `..` after a name. The file system follows a link in that name
    /// before it reads the `..`, so the text does not say which directory the path names.
    ParentAfterName,
    /// The path in the file could not be resolved.
    Path(PathError),
    /// The Git directory has a `commondir` file but is not directly under the `worktrees` directory
    /// of the common directory it names.
    NotInWorktrees,
    /// The Git directory has a `commondir` file, and its `gitdir` file is missing or does not name
    /// the folder's `.git`.
    NotLinkedBack,
}

impl fmt::Display for GitDirError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "the file is larger than {MAX_GITFILE_BYTES} bytes"),
            Self::NotText => f.write_str("the file is not UTF-8 text"),
            Self::NotGitFile => f.write_str("the .git file does not start with `gitdir: `"),
            Self::Empty => f.write_str("the file names no path"),
            Self::ParentAfterName => f.write_str("the path in the file holds a `..` after a name"),
            Self::Path(e) => write!(f, "the path in the file is not valid: {e}"),
            Self::NotInWorktrees => f.write_str("the Git directory is not in the `worktrees` directory of its common directory"),
            Self::NotLinkedBack => f.write_str("the Git directory's `gitdir` file does not name this folder's .git file"),
        }
    }
}

impl std::error::Error for GitDirError {}

/// The path text of a `.git` file: the text after `gitdir: `, without the line feeds and carriage
/// returns that end the file. Other white space at the end is part of the path, as Git reads it.
pub fn parse_gitfile(contents: &[u8]) -> Result<&str, GitDirError> {
    let text = small_text(contents)?;
    let path = text.strip_prefix("gitdir: ").ok_or(GitDirError::NotGitFile)?;
    non_empty(without_line_ends(path))
}

fn without_line_ends(text: &str) -> &str {
    text.trim_end_matches(['\n', '\r'])
}

/// The path of the Git directory of the working tree `work_tree`, as its `.git` entry names it.
///
/// `work_tree` must be the folder's canonical path: the one the file system gives after it follows
/// every link (`std::fs::canonicalize`). `dot_git` is what `work_tree/.git` is. A path in a `.git`
/// file that is not absolute is relative to `work_tree`, as Git reads it, and one with a `..` after a
/// name returns [`GitDirError::ParentAfterName`].
///
/// The path may still lead through a link. Canonicalize it before reading the `commondir` and
/// `gitdir` files in it and passing it to [`worktree_link`] and [`locate`].
pub fn git_dir_path(work_tree: &AbsPath, dot_git: DotGit<'_>) -> Result<AbsPath, GitDirError> {
    match dot_git {
        DotGit::Directory => work_tree.resolve(".git").map_err(GitDirError::Path),
        DotGit::File(contents) => resolve_link(work_tree, parse_gitfile(contents)?),
    }
}

/// The paths that the `commondir` and `gitdir` files in `git_dir` name, or `None` when there is no
/// `commondir` file, as in a main clone or a submodule.
///
/// `git_dir` must be the canonical path of the directory that holds the files. A path in either
/// file that is not absolute is relative to `git_dir`, and one with a `..` after a name returns
/// [`GitDirError::ParentAfterName`]. A `commondir` file without a `gitdir` file that
/// names a `.git` returns [`GitDirError::NotLinkedBack`].
pub fn worktree_link(git_dir: &AbsPath, files: WorktreeFiles<'_>) -> Result<Option<WorktreeLink>, GitDirError> {
    let Some(commondir) = files.commondir else { return Ok(None) };
    let common_dir = resolve_link(git_dir, path_text(commondir)?)?;
    let back = path_text(files.gitdir.ok_or(GitDirError::NotLinkedBack)?)?;
    let dot_git = resolve_link(git_dir, back)?;
    let work_tree = dot_git.resolve("..").map_err(GitDirError::Path)?;
    // A separator or a `.` part at the end names a folder, and a worktree's `.git` is a file.
    let names_a_folder = matches!(back.rsplit(|c| git_dir.style().is_separator(c)).next(), Some("" | "."));
    if names_a_folder || !same_path(&work_tree.resolve(".git").map_err(GitDirError::Path)?, &dot_git) {
        return Err(GitDirError::NotLinkedBack);
    }
    Ok(Some(WorktreeLink { common_dir, work_tree }))
}

/// The Git directory and common Git directory of the working tree `work_tree`.
///
/// `git_dir` is the path [`git_dir_path`] returned, and `link` is what [`worktree_link`] returned
/// for it. The caller must canonicalize `work_tree`, `git_dir` and both paths of `link`
/// (`std::fs::canonicalize`) first: the paths are compared as text, and a path that leads through a
/// link can name another directory than its text does.
///
/// Without a `link` the Git directory is also the common one. With one, the folder must be a linked
/// worktree as Git writes it: `git_dir` is directly under `<common>/worktrees`, and the `gitdir`
/// file names `work_tree/.git`. Any other folder with a `link` returns
/// [`GitDirError::NotInWorktrees`] or [`GitDirError::NotLinkedBack`], so a folder cannot name
/// another clone's directory as its own common directory. A worktree that was moved without
/// `git worktree move` has no valid link until `git worktree repair` updates the file.
///
/// ```
/// use craft_project_id::{AbsPath, DotGit, PathStyle, WorktreeFiles, git_dir_path, locate, worktree_link};
///
/// let app = AbsPath::parse("/src/app", PathStyle::Posix).unwrap();
/// let main = locate(&app, &git_dir_path(&app, DotGit::Directory).unwrap(), None).unwrap();
///
/// let fix = AbsPath::parse("/src/app-fix", PathStyle::Posix).unwrap();
/// let git_dir = git_dir_path(&fix, DotGit::File(b"gitdir: /src/app/.git/worktrees/app-fix\n")).unwrap();
/// // Canonicalize `git_dir` here, then read the two files in it.
/// let files = WorktreeFiles { commondir: Some(b"../..\n"), gitdir: Some(b"/src/app-fix/.git\n") };
/// let link = worktree_link(&git_dir, files).unwrap();
/// // Canonicalize both paths of `link` here.
/// let worktree = locate(&fix, &git_dir, link.as_ref()).unwrap();
/// assert!(worktree.is_linked_worktree());
/// assert_eq!(worktree.common_dir(), main.common_dir());
/// ```
pub fn locate(work_tree: &AbsPath, git_dir: &AbsPath, link: Option<&WorktreeLink>) -> Result<GitDirs, GitDirError> {
    let (common_dir, kind) = match link {
        None => {
            let own = work_tree.resolve(".git").map_err(GitDirError::Path)?;
            (git_dir.clone(), if same_path(git_dir, &own) { GitDirKind::Main } else { GitDirKind::Separate })
        }
        Some(WorktreeLink { common_dir, work_tree: linked }) => {
            let worktrees = common_dir.resolve("worktrees").map_err(GitDirError::Path)?;
            let parent = git_dir.resolve("..").map_err(GitDirError::Path)?;
            if !same_path(&parent, &worktrees) {
                return Err(GitDirError::NotInWorktrees);
            }
            if !same_path(linked, work_tree) {
                return Err(GitDirError::NotLinkedBack);
            }
            (common_dir.clone(), GitDirKind::LinkedWorktree)
        }
    };
    Ok(GitDirs { git_dir: git_dir.clone(), common_dir, kind })
}

/// Whether two canonical paths name one entry. Canonical names have the letter case the disk
/// holds, and a Windows folder can be case-sensitive, so the names must have the same case too.
fn same_path(a: &AbsPath, b: &AbsPath) -> bool {
    a == b && a.names().eq(b.names())
}

/// `text`, the path in one of Git's files, resolved against `folder`, the canonical path of the
/// folder that holds the file. A `..` is accepted only before the first name, where the names it
/// removes are those of `folder`, which are not links.
fn resolve_link(folder: &AbsPath, text: &str) -> Result<AbsPath, GitDirError> {
    let mut after_name = false;
    for part in text.split(|c| folder.style().is_separator(c)) {
        match part {
            "" | "." => {}
            ".." if after_name => return Err(GitDirError::ParentAfterName),
            ".." => {}
            _ => after_name = true,
        }
    }
    folder.resolve(text).map_err(GitDirError::Path)
}

/// The path in a `commondir` or `gitdir` file, without the line ends that end the file.
fn path_text(contents: &[u8]) -> Result<&str, GitDirError> {
    non_empty(without_line_ends(small_text(contents)?))
}

fn small_text(contents: &[u8]) -> Result<&str, GitDirError> {
    if contents.len() > MAX_GITFILE_BYTES {
        return Err(GitDirError::TooLarge);
    }
    std::str::from_utf8(contents).map_err(|_| GitDirError::NotText)
}

fn non_empty(text: &str) -> Result<&str, GitDirError> {
    if text.is_empty() { Err(GitDirError::Empty) } else { Ok(text) }
}
