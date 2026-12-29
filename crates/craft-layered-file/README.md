# craft-layered-file

Text files assembled from a shared base and per-device sections, such as a user-level rules file
that every machine shares except for a few lines of its own. The crate composes the file one device
writes, reads it back, refuses to write over an edit made outside the program, and holds the
three-way diff and the choices for a conflict.

Every function except those of `RealFs` and `write_checked` runs on the caller's thread, starts no
thread, takes no lock and does no I/O. `write_checked` reads and writes through the
`ManagedFileFs` it is given, so with `RealFs` it does file I/O and can block on the file system.

## Scopes

| `Scope` | What each device writes |
|---------|-------------------------|
| `MachineSpecific` | its own text |
| `Synced` | the same text as every other device |
| `SharedBase` | the shared base, then its own section between a begin and an end marker |

## Markers

A `Markers` value is a program's tag (1 to 32 lowercase ASCII letters, digits and `-`, starting
with a letter) and the file's `CommentSyntax`, so the programs that read the file skip the markers:

```text
<!-- app:v1 machine dev-1 begin -->
<!-- app:v1 machine dev-1 end -->
```

in `CommentSyntax::Html` (Markdown), and `# app:v1 machine dev-1 begin` in `CommentSyntax::Hash`
(ignore files). A marker names its device by a `DeviceId` only: 1 to 64 ASCII letters, digits,
`-` and `_`. Pass the device's random id; every device that receives the file can read it.

A line is marker-shaped when, after its leading byte order marks (U+FEFF), it opens a comment
(`<!--` after optional white space, or one or more `#` with no white space in front), then has
optional white space, the tag in any letter case, optional white space and a `:`. Every
marker-shaped line counts as a marker. `Markers::classify` reads one as `Begin`, `End`,
`UnknownVersion` or `Unreadable`, and `Markers::check_text` refuses a text that holds one, naming
the line. White space at the end of a marker line is ignored.

In `CommentSyntax::Hash`, a `#` line with spaces or tabs in front is ordinary text, also when the
rest of it reads as a marker: [an ignore file](https://git-scm.com/docs/gitignore) has a comment
only where a line starts with `#`, so the indented line is a pattern. A base or section can hold
such a line.

## Composing and reading back

`compose(scope, base, section, device, markers)` returns the file the device writes. For
`MachineSpecific` and `Synced` that is the base, unchanged. For `SharedBase`, a base or section that
does not end with a line break gets one, except a base that is only a byte order mark, which stays
in front of the begin marker, and the markers use `\r\n` when the base or the section does.
`compose` refuses a base or section with a marker-shaped line, a section for a scope
without sections, and a file larger than `MAX_FILE_BYTES` (1 MiB).

`read_file` reads a file back into the text before the section, the section and the text after it.
A shared-base file holds at most one section, the device's own. These stop the read with a
`Damaged` value that names the line: a marker in a file of another scope, a marker of another
device or of another version, an unreadable marker, a second section, a begin or end marker
without its pair, and an indented `#` line in the marker shape in a shared-base file without a
section, as when someone indents both markers by hand. A program writes nothing to a damaged file,
and `Conflict::resolve` refuses every choice for one with `ResolveError::FileDamaged` until the
user repairs or deletes it. A byte order mark at the start of the file stays in the text before the
section.

`local_edit` compares the file with the base and section of the last write. An edit inside the
section is `LocalEdit::Section` with the new section text. An edit elsewhere is
`LocalEdit::Outside`, and the user picks where it belongs: `Parts::into_base` makes the text
outside the section the new base, and `Parts::into_section` moves the text added after the base
into the section, when the base itself did not change. A byte order mark at the start of the file
stays at the start of the base.

## Checked writes

`write_checked(fs, path, expect, bytes)` reads the file again before it writes. It writes only when
the file is missing and `expect` is `Expect::Absent`, or when the file's `ContentHash` (SHA-256)
is the expected one, the hash of the last write. Otherwise it writes nothing and returns
`WriteOutcome::Changed` with what the file holds: its bytes, `Found::Missing`, or
`Found::TooLarge` for a file over 1 MiB, which is not read into memory.

A first write (`Expect::Absent`) creates the file with `ManagedFileFs::create_new`, which keeps a
file another program created in the meantime; `write_checked` then returns `WriteOutcome::Changed`
with that file. A later write (`Expect::Hash`) goes through `ManagedFileFs::replace`, which reads
the file once more just before the replacement and leaves it as it is when its hash changed. A
write by another program that lands between that last read and the replacement is overwritten,
and a change made after the replacement is found by the next write's check.

`ManagedFileFs` is the file system it uses. `RealFs`, built for every target but `wasm32`, reads
with a size check first and writes through `craft-atomic`. A read of a path that is not a regular
file, such as a folder (also a folder path that ends in a separator), a FIFO or a device such as
`NUL` on Windows, fails with `io::ErrorKind::InvalidInput` on every platform. A read returns
`Found::Missing` when no file exists at the path, which includes a symbolic link that names a
missing file. A first write through such a link creates the file that the link names and keeps
the link; when the folder of that file does not exist, the write fails with an `io::Error`. On Unix
the file is opened with `O_NONBLOCK`, so a FIFO does not block the read.

`craft-atomic` writes a temporary file beside the target. A new file is linked into place, which
fails when a file already exists there. On a volume without hard links, such as FAT or exFAT, a
first write creates nothing and fails with `io::ErrorKind::Unsupported`. On Unix, a link that the
system denies with `EPERM` gives the same error, because such volumes report `EPERM` too. A link
that fails for another reason keeps its own error. When the path is a symbolic link to a missing
file, it is followed again just before the new file is linked into place. When the link was
replaced, removed or names another file by then, nothing is created and `WriteOutcome::Changed`
returns what the path holds. That is `Found::Missing` when it holds no file, and the first write
can then be tried again. When the links form a loop by then, the write fails with
`io::ErrorKind::InvalidInput`.

A replacement reads the target again after the temporary file is written and flushed, before each
attempt to rename it over the target, so a replacement whose first rename succeeds reads the file
twice. When the path is a symbolic link that names another file by then, nothing is replaced and
`WriteOutcome::Changed` returns what that file holds.

## Conflicts

`assess(last_written, disk, item, theirs_device)` compares the file on disk (`None` when missing)
and the item's text with the text last written:

| Result | When |
|--------|------|
| `Clean` | the file and the item hold the last written text |
| `Incoming` | only the item changed; its text waits for the user's review |
| `Converged` | both changed, to the same text |
| `Review(Conflict)` | the file changed or was deleted; `Conflict::kind` is `LocalEdit`, `Missing` or `Both` |

Until the user picks a `Choice`, the file stays as it is. `Conflict::diff` gives the three-way line
diff, `Conflict::merge_draft` a merged text with each conflict between `<<<<<<< mine`, `=======`
and `>>>>>>> theirs` lines, and `Conflict::resolve` turns a choice into a `Resolution`:

| `Choice` | `Resolution` |
|----------|--------------|
| `KeepMine` | `Adopt` the file's text into the item, or `Unmanage` a deleted file |
| `TakeTheirs` | `Write` the item's text |
| `Merge(text)` | `Write` the merged text; refused while it holds a `<<<<<<< mine` or `>>>>>>> theirs` line, also one with a leading byte order mark or trailing white space |
| `KeepBoth` | `Sections`: an empty shared base (a byte order mark when either text starts with one) with each device's text, without its markers and that mark, as its section; needs the file on disk and a change from another device |

The texts are whole files, markers included. `Conflict::resolve` takes the file's scope and this
device, and the file on disk and every text a resolution keeps must read back with `read_file` for
them. A resolution that writes uses `Conflict::expect` with `write_checked`, so a file that changed
again while the user chose is a new conflict. `Adopt` and `Unmanage` write no file: read the file
again before carrying one out, and call `assess` again when it no longer holds what
`Conflict::expect` says.

A program that stops after a same-scope write and before it records the new text and hash calls
`assess` with the old ones when it starts again. When the item already holds the file's text, the
result is `Converged`, and the caller only records the text and its hash. Every other result is
handled as in the table above.

`KeepBoth` can change the item's scope to `SharedBase` as well as rewriting the file. Persist a
pending conversion before writing either resource. Record the expected old file hash and item
revision, the intended item and scope, and the hash of this device's composed text. A caller can
write the file first with `write_checked`, then save the item only if its revision still matches.
Clear the pending conversion after both changes are durable.

On restart, compare the file hash and item revision with the saved conversion. If both match the
old state, retry the same checked write. If the file already matches the composed text and the
item is still at its old revision, finish the checked item update using the saved `SharedBase`
scope. If both match the intended state, clear the pending conversion. Any other combination
requires review before writing either resource again. This lets the caller recognize the new
section markers during recovery even when the stored item still has its old scope.

## Three-way diff

`diff3(ancestor, mine, theirs)` returns hunks of whole lines borrowed from the input: `Same`,
`Mine`, `Theirs`, `Both` (the same change on both sides) and `Conflict`. Changes of the two sides
that overlap or touch in the ancestor, such as two insertions at the same line, form one hunk.
Reading each side's lines from the hunks in order gives back that side's text. `merge` takes
one-sided changes and equal changes and marks each conflict.

The line diff uses the Myers algorithm from `similar`. It recognizes large replacements early
when the changed bodies share no lines or retain up to four lines in the same order that each
occur once per body. A short common header or footer can stay in place when no body line matches
it. Comparing large, heavily edited inputs with other common lines can still be slow. Each input
is capped at `MAX_DIFF_LINES` (10,000) lines. Run the diff on a thread that can wait.

## Costs

`compose`, `read_file`, `local_edit` and `ContentHash::of` take time linear in the file. Run
`cargo bench -p craft-layered-file` for the time per call on a 64 KiB file and for the diff.

## Tests and fuzzing

The tests are one binary, `tests/it`. `tests/it/diff3.rs` is the three-way diff test set, and
`tests/it/hostile.rs` runs every parser on damaged input with `craft-testkit`. `fuzz/` has three
`cargo fuzz` targets: `markers` (reading files back in both comment syntaxes), `merge`, and `hash`
(`ContentHash::parse_hex`).

## License

MIT OR Apache-2.0.
