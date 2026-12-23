//! Project identity that does not depend on where a project is checked out.
//!
//! A Git repository is identified by its root commits (the commits with no parent that its
//! default branch reaches) and the normalized URLs of its remotes. Two folders hold the same
//! project when their root commit sets share a commit and at least one remote matches; see
//! [`Identity::compare`] for the cases where one side has no remote or no known roots.
//!
//! The crate holds the rules only. It reads no files and runs no Git command: the caller reads
//! the remote URLs, walks the history for root commits, reads the `.git` file of a folder and
//! canonicalizes its paths, and passes what it read to these functions.
//!
//! - [`normalize_remote`] turns the `https`, `ssh://`, `git://` and `scp`-style forms of a remote
//!   URL into one [`RemoteUrl`], without the user name (kept only for an SSH path in the user's home
//!   folder), the password, the default port, the host's letter case or a trailing `.git`.
//! - [`RootSet`] is a sorted set of [`CommitId`]s, and [`RootRecord`] keeps the default branch tip
//!   a walk reached, so the next walk covers only the new commits.
//! - [`git_dir_path`], [`worktree_link`] and [`locate`] find a folder's Git directory and common Git
//!   directory from its `.git` entry. A linked worktree and its main clone share the common
//!   directory, and a folder counts as a linked worktree only when the Git directory names it in
//!   return.
//! - [`AbsPath`] parses absolute paths in [`PathStyle::Posix`] and [`PathStyle::Windows`] form,
//!   and [`RelPath`] and [`StoredPath`] record a path relative to a project root so that it
//!   resolves under the project's folder on another machine.
//!
//! Every function runs on the caller's thread and does no I/O. Building or extending a
//! [`RootSet`] or an [`Identity`] sorts its input, which takes O(n log n) time; every other
//! function takes time linear in its input or less.

mod gitdir;
mod identity;
mod path;
mod roots;
mod url;

pub use gitdir::{
    DotGit, GitDirError, GitDirKind, GitDirs, MAX_GITFILE_BYTES, WorktreeFiles, WorktreeLink, git_dir_path, locate, parse_gitfile, worktree_link,
};
pub use identity::{Identity, Match};
pub use path::{AbsPath, MAX_PATH_BYTES, PathError, PathStyle, RelPath, StoredPath};
pub use roots::{CommitId, CommitIdError, RootRecord, RootSet, WalkPlan};
pub use url::{MAX_URL_BYTES, RemoteUrl, UrlError, normalize_remote};
