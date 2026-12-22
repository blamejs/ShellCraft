# craft-project-id

Project identity that does not depend on the folder a project is checked out in. The same Git
repository is recognized in any folder, on any machine, in POSIX and Windows path styles, in each
linked worktree and in a fresh clone.

The crate holds the rules only. It reads no files and runs no Git command: the caller reads the
remote URLs, walks the history for root commits, reads a folder's `.git` entry and canonicalizes its
paths, and passes what it read to these functions. Every function runs on the caller's thread, starts no thread and takes
no lock. Building or extending a `RootSet` or an `Identity` sorts its input, which takes
O(n log n) time; every other function takes time linear in the size of its input or less.

## Remote URLs

`normalize_remote` reads a remote URL in the forms Git accepts for a network remote:
`https://`, `http://`, `ssh://`, `git+ssh://`, `ssh+git://`, `git://` and the `scp` form
`[user@]host:path`. The result, a `RemoteUrl`, keeps:

- the host in lowercase, without a trailing `.`, and an IPv6 address in brackets in its
  canonical form (`[2001:db8::1]` for `[2001:0DB8:0:0:0:0:0:1]`);
- the port, only when it is not the scheme's default (443, 80, 22 or 9418);
- the path without its leading and trailing `/`, empty segments or a trailing `.git`.

HTTP and HTTPS paths decode valid `%XX` escapes except `%2F` and `%25`, which are kept in
uppercase. SSH and Git URL paths (`ssh://`, `git+ssh://`, `ssh+git://` and `git://`) decode every
valid escape. The `scp` form does not decode escapes. In every form, the stored path writes a
literal `%` as `%25`, including a `%` that starts no valid escape. An escaped HTTP `/` is written
as `%2F` and stays inside its path segment.

SSH and Git URLs also decode escapes in the host and port, as Git does: `ssh://h%6Fst.example/app`
names the host `host.example`, and `ssh://host.example:%32%32/app` names port 22. An escape there
may stand only for an ASCII letter, a digit, `-`, `.` or `_`; one that decodes to `/`, `@`, `:`,
`[`, `]`, `%` or a control character returns `UrlError::Host`. In the user name and password of
an SSH or Git URL, an escape that decodes to `/`, `@`, `:`, `[`, `]` or a control character also
returns `UrlError::Host`, so `ssh://evil%2F@host.example/app` is refused. HTTP and HTTPS URLs
decode escapes in the host under the same rule, as Git's HTTP client does
(`https://h%6Fst.example/app` names `host.example`), but not in the port, so
`https://host.example:%34%34%33/app` returns `UrlError::Port`. The host of the `scp` form is not
decoded, so an escape in it returns `UrlError::Host`.

Git reads the host of an SSH URL, a Git URL and the `scp` form from the first `@[` that a `]`
follows, wherever it is in the URL. These forms return `UrlError::Host` when the user name holds an
`@`, `[` or `]`, and when the path holds such an `@[` and no `user@[address]` comes before it. An
HTTP or HTTPS URL whose user name or password holds an unescaped `@` also returns `UrlError::Host`,
as Git's HTTP client refuses it.

The scheme, the user name and any password are dropped, so `https://host/team/app.git`,
`git@host:team/app` and `ssh://git@host:22/team/app/` give the same `RemoteUrl`. In the `scp` form
`host:team/app` and `host:/team/app` give the same path. A path in the user's home folder on the
server (`host:~/app` or `ssh://host/~/app`) keeps its leading `~`. The path's letter case is kept.

A local path (`/srv/app.git`, `../app`, `C:\app`, `file://...`) returns `UrlError::LocalPath`,
since it does not name the repository on another machine. A URL with a query or a fragment, a `.`
or `..` path segment, a control character, or more than 4,096 bytes is refused.

## Root commits

A `CommitId` is a 20-byte (SHA-1) or 32-byte (SHA-256) object id. A `RootSet` holds the commits
with no parent that the default branch reaches, sorted and without repeats; `shares_root` steps
through two sets once and does not allocate.

A `RootRecord` keeps a set together with the branch tip its walk reached. `plan` tells the caller
what to walk when the tip moves: nothing when it has not moved, only the new commits when the old
tip is still an ancestor (`WalkPlan::Since`), and the whole history after a rewrite
(`WalkPlan::Full`). `advance` adds the roots a `Since` walk found.

## Identity

An `Identity` is a root set, or none when the roots are unknown, together with a set of
`RemoteUrl`s. `Identity::compare` returns:

| Result | When |
|--------|------|
| `RootsAndRemote` | the root sets share a commit and a remote matches |
| `RootsOnly` | the root sets share a commit and one side has no remote |
| `RemoteOnly` | one side's roots are unknown (a shallow clone, an empty repository, a walk still running) and a remote matches |
| `None` | anything else, including a fork clone and its upstream clone that share roots but no remote |

Remote URLs are local settings that any repository can change, and any repository can carry
another project's root commit, so a match means the folders hold the same project if the user
agrees. When to ask the user is for the caller to decide.

## Worktrees

The caller finds a folder's Git directories in these steps:

1. Canonicalize the folder's path (`std::fs::canonicalize`) and parse it with `AbsPath::parse`.
2. Pass it to `git_dir_path` with what its `.git` entry is: `DotGit::Directory`, or `DotGit::File`
   with the file's contents. The result is the path the entry names.
3. Canonicalize that path, read the `commondir` and `gitdir` files in it, if they exist, and pass
   their contents (`WorktreeFiles`) to `worktree_link`. The result is `None` without a `commondir`
   file, and otherwise a `WorktreeLink` with the common Git directory and the folder that holds the
   worktree's `.git` file.
4. Canonicalize both paths of the `WorktreeLink`, if there is one. The folder is not a linked worktree
   when one of them does not exist. Canonicalize the folder and not its `.git` file, since a `.git`
   that is a link to another worktree's `.git` file has that file's canonical path.
5. Pass the folder, the Git directory and the `WorktreeLink` to `locate`, which returns the Git
   directory, the common Git directory and a `GitDirKind`.

The crate compares paths as text, so the results are right only for canonical paths. A path in
one of the files with a `..` after a name (`link/../app`) returns `GitDirError::ParentAfterName`,
since the file system follows a link in that name before it reads the `..`. The paths Git writes,
such as `../..` and `../app/.git/worktrees/fix`, have each `..` before the first name.

| `GitDirKind` | When |
|--------------|------|
| `Main` | the Git directory is the folder's own `.git` directory |
| `LinkedWorktree` | the Git directory is directly under `<common>/worktrees`, and its `gitdir` file names the folder's `.git` |
| `Separate` | the Git directory is elsewhere and has no `commondir` file: a submodule, a clone made with `--separate-git-dir`, or a `.git` that is a link |

A linked worktree has its own Git directory and shares the common directory with its main clone, so
for `Main` and `LinkedWorktree` the common directory is the key for anything kept once per clone. A
folder can name any directory in its `.git` file, and nothing in a `Separate` Git directory shows
that it belongs to the folder, so add the folder to the key there. Use the text of the paths
(`to_string`) as the key: `AbsPath` compares Windows paths without letter case, and two folders in a
case-sensitive Windows folder can differ in case alone. `locate` compares the names of the canonical
paths with their letter case. A folder with a `commondir` file
that is not a linked worktree returns `GitDirError::NotInWorktrees` or `GitDirError::NotLinkedBack`,
and has no key. A worktree that was moved without `git worktree move` has no valid link until Git or
`git worktree repair` updates its `gitdir` file.

Only the line feeds and carriage returns at the end of each file are removed, and a relative path in
it is resolved against the folder that holds the file, as Git reads them. Files over 8 KiB are
refused.

## Paths

`AbsPath::parse` reads an absolute path in `PathStyle::Posix` or `PathStyle::Windows`. In the
Windows style it reads `C:\...`, `\\server\share\...`, both with `\` or `/` separators, and their
`\\?\` and `\\?\UNC\` forms; it refuses device paths (`\\.\`), `\dir` (no drive), `C:dir`
(relative to the drive's current folder), and a `\\?\` path with a name that names another file
once the prefix is removed (`.`, `..`, a trailing dot or space, a device name). `.` and `..` are
resolved as text. The Windows forms without `\\?\` drop trailing dots and spaces the way
`GetFullPathNameW` does. A name followed by a separator loses one trailing dot when the character
before it is not a dot, so `C:\work.\app` is `C:\work\app`, while `C:\work..\app` and
`C:\work \app` are other folders. When the path does not end with a separator, its last name loses
all its trailing dots and spaces, and is dropped if nothing is left: `C:\work\app. .` and
`C:\work\app\...` are `C:\work\app`. With no name left, the share name is trimmed the same way. The
server name and all other names keep their dots and spaces. Windows paths compare by the uppercase
table Windows uses for file names (`RtlUpcaseUnicodeChar`), so `é` and `É` are one name. A letter
whose uppercase does not lead back to it (`ı`, `ſ`, `ς`, `ǅ`, `µ`), a case pair the table does not
hold (`ɪ` and `Ɪ`), and any character outside the Basic Multilingual Plane is compared as it is.
POSIX paths compare byte for byte, and `Hash` agrees with equality.

A `RelPath` is a path relative to a folder, written with `/` and never leading above the folder.
`StoredPath::record` stores a path inside a project root as a `RelPath` and any other path as
written, marked machine specific. A Windows path inside the root with a name that `join` refuses,
such as `dir ` or `CON`, is also stored as written, and so is one whose `RelPath` joined to the
root would pass the length limit below. `StoredPath::resolve` resolves a stored
`RelPath` under the root the project has on the reading machine, in either style. `join` and
`resolve` refuse a result longer than 32 KiB when written out, the limit the parsers read. In the
Windows style they refuse names Windows paths cannot hold (`<>:"|?*`, characters U+0001 to U+001F, a
trailing dot or space, and device names such as `CON`, `COM1` and `LPT²`).

## Tests and fuzzing

`tests/it/hostile.rs` runs every parser on damaged copies of valid input with
`craft_testkit::hostile`. The fuzz targets in `fuzz/` cover the URL and path parsers, the commit id
parsers, and the readers of the `.git`, `commondir` and `gitdir` files. The hostile-input test and the
`remote_url` target also check that the host of an SSH URL, a Git URL and the `scp` form is the one
Git reads. The fuzz targets need a nightly toolchain and run from the crate's folder:

```sh
cargo +nightly fuzz run remote_url
cargo +nightly fuzz run paths
```

`cargo bench -p craft-project-id` prints the time per call of each operation.

## License

MIT OR Apache-2.0.
