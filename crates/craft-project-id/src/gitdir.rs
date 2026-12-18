//! A folder's Git directory and common Git directory, from its `.git` entry.

use std::fmt;

use crate::path::{AbsPath, PathError};

/// The largest `.git` file or `commondir` file [`locate`] reads, in bytes.
pub const MAX_GITFILE_BYTES: usize = 8 * 1024;

/// What a folder's `.git` entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DotGit<'a> {
    /// A directory: the folder is a main clone's working tree.
    Directory,
    /// A file, with its contents: the folder is a linked worktree or a submodule, and the file
    /// names its Git directory in a `gitdir: <path>` line.
    File(&'a [u8]),
}

/// A folder's Git directory and its common Git directory.
///
/// A linked worktree has a Git directory of its own (`<common>/worktrees/<name>`) and shares the
/// common directory with its main clone, so the common directory is the key under which a
/// clone's identity is cached for all its worktrees.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GitDirs {
    git_dir: AbsPath,
    common_dir: AbsPath,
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

    /// Whether the folder is a linked worktree: its Git directory is not the common one.
    pub fn is_linked_worktree(&self) -> bool {
        self.git_dir != self.common_dir
    }
}

/// Why [`locate`] or [`parse_gitfile`] did not accept its input.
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
    /// The path in the file could not be resolved.
    Path(PathError),
}

impl fmt::Display for GitDirError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "the file is larger than {MAX_GITFILE_BYTES} bytes"),
            Self::NotText => f.write_str("the file is not UTF-8 text"),
            Self::NotGitFile => f.write_str("the .git file does not start with `gitdir: `"),
            Self::Empty => f.write_str("the file names no path"),
            Self::Path(e) => write!(f, "the path in the file is not valid: {e}"),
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

/// The Git directory and common Git directory of the working tree `work_tree`.
///
/// `dot_git` is what `work_tree/.git` is. `commondir` is the contents of the `commondir` file in
/// the Git directory, or `None` when there is no such file. A path in either file that is not
/// absolute is relative to the folder that holds the file, as Git reads it.
///
/// ```
/// use craft_project_id::{AbsPath, DotGit, PathStyle, locate};
///
/// let style = PathStyle::Posix;
/// let main = locate(&AbsPath::parse("/src/app", style).unwrap(), DotGit::Directory, None).unwrap();
/// let worktree = locate(
///     &AbsPath::parse("/src/app-fix", style).unwrap(),
///     DotGit::File(b"gitdir: /src/app/.git/worktrees/app-fix\n"),
///     Some(b"../..\n"),
/// )
/// .unwrap();
/// assert!(worktree.is_linked_worktree());
/// assert_eq!(worktree.common_dir(), main.common_dir());
/// ```
pub fn locate(work_tree: &AbsPath, dot_git: DotGit<'_>, commondir: Option<&[u8]>) -> Result<GitDirs, GitDirError> {
    let git_dir = match dot_git {
        DotGit::Directory => work_tree.resolve(".git"),
        DotGit::File(contents) => work_tree.resolve(parse_gitfile(contents)?),
    }
    .map_err(GitDirError::Path)?;
    let common_dir = match commondir {
        None => git_dir.clone(),
        Some(contents) => {
            let text = non_empty(without_line_ends(small_text(contents)?))?;
            git_dir.resolve(text).map_err(GitDirError::Path)?
        }
    };
    Ok(GitDirs { git_dir, common_dir })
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
