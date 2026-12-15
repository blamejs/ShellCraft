# craft-vault

The log of an end-to-end encrypted vault that several devices share: signed entries in one hash
chain, signed heads that show rollback, forks and withheld entries, an outbox of writes that no
back end has accepted yet, the per-item keys and sync scopes that items are sealed with, and the
grants that open a secret item after the user's presence or within its grace period. The
crate does no I/O, reads no clock and takes its randomness from the caller, and it compiles for
`wasm32-unknown-unknown`.

## Entries and the log

An `Entry` has a fixed 176-byte header, a 64-byte Ed25519 signature over the header, and a body of
at most 64 KiB that the caller has already sealed. The header holds the vault id, the sequence, the
previous entry's hash, the signing device, the time by the device's clock, the item id, the
writer's Lamport counter for the item, the hash of the item's key-wrap set, and the body's BLAKE3
hash and length. An entry's hash covers its header and signature, and the next entry names it as
its previous hash.

`Log::new` opens an empty log with the vault's first device and its public key, which a device
learns when it joins the vault. The first entry must be that device adding itself. After that,
`Log::accept` adds an entry only when its sequence is the log's length, its previous hash is the
head's hash, and its signature verifies against the key of a device that a verified device-add
entry added. A device-add entry's body is the new device's id, its 32-byte Ed25519 key and its
1,216-byte X-Wing wrap key (`craft-keywrap`). It must name a new device id, a new, usable signing
key and a valid wrap key that no device and no recovery key in the vault has, and a vault holds at
most 16 devices. A recovery-key entry sets the vault's recovery key: its body is one wrap key,
which no device may already have. The log accepts it only as the vault's second entry, at sequence
1, when the vault holds only the first device, so the first device sets the recovery key when it
creates the vault, and no later entry from any device can set or replace it. A vault created
without one has no recovery key. An entry the log already holds is reported as `AlreadyHeld`; a different entry
at a held sequence is a fork. The log keeps 32 bytes per entry, the entry hashes, and not the
bodies, plus its device-add and recovery-key entries, at most 17, which a checkpoint carries.

`Log::compare` tells how another log's head relates to this one: the same, ahead, behind (a back
end that shows it has rolled back or is withholding entries), or forked.

## Heads

A `SignedHead` is a device's signed statement of its last entry and the time. A `HeadBook` holds
the heads of one vault, and refuses a head or a log of another. `HeadBook::record`
checks a head against the device's key in the log and keeps the newest one from each device. A
head that names a later entry replaces the kept one; a head that names the same entry replaces it
when its time is later, or when the kept head's time is more than 5 minutes ahead of this device's
clock, so a device whose clock ran ahead can confirm views again once it is corrected. When two
heads of one device name different entries, in whichever order they arrive, the one that names the
earlier entry must not have the later time; otherwise the head that arrives second is refused as
`WentBack`. The check is skipped when that later time is more than 5 minutes ahead of this
device's clock. Two heads of one device that name different entries at one sequence are refused as
`Conflict`. `HeadBook::report` lists the devices whose head forks from the log, the devices ahead
of it, and the devices whose head is past what a back end shows, compares the back end's head with
the log, and says whether another device's head confirms this device's view: it must name an entry
the log holds with the same hash, be less than the given age old (`FRESH_HEAD_MS`, 24 hours, is the
usual value), and be at most 5 minutes ahead of this device's clock. The entry may be any entry of
the log, so a head confirms the entries up to the one it names. A vault with one device reports
`SingleDevice`, and an empty log reports `Unconfirmed`.

## Outbox

`Outbox` holds this device's writes as `EntryDraft`s, oldest first. It refuses a write past its
bounds (4,096 drafts and 16 MiB by default) and never drops one it holds. `Outbox::batch` signs the
oldest drafts, at most 32 entries and 1 MiB by default, as the entries that follow the log's head.
When a back end refuses a batch because another device appended first, the caller accepts the new
entries into the log and calls `batch` again, which signs the same drafts after the new head. When
a back end accepts entries, the caller accepts them into the log and calls `Outbox::acknowledge`.

`batch` also takes the device's `WrapStore`. An item whose scope is `AllDevices` and whose key is
wrapped per device needs a wrap for every device added before its entry, so a draft wrapped before
another device's add arrived, or before an earlier draft in the outbox that adds a device, is stale.
`batch` ends before the first stale draft and returns `OutboxError::StaleWraps` when that is the
oldest one, so it does not sign an entry that `check_wraps` would refuse for a missing device
wrap. `Outbox::stale` lists the
stale drafts with their index, item and the devices they leave out; a draft whose wrap set the
store does not hold leaves out every device. The caller wraps the item key again with
`wrap_to_scope`, keeps the records with `WrapStore::insert`, and passes the hash it returns to
`Outbox::replace_wrap_set`, which keeps the draft's place and body. `wrap_to_scope` wraps only to
devices in the log, so when the missing device is added by an earlier draft in the outbox, the
caller first sends the batch that holds that add, accepts and acknowledges it, and then wraps the
item again against the updated log. Items under the vault key and items scoped to a list of devices
or to one device are never stale.

## Item keys and sync scopes

Every version of an item is sealed with XChaCha20-Poly1305 under the item's own 32-byte `ItemKey`,
with a random 24-byte nonce from the caller's `CryptoRng`. The associated data covers the vault id,
the item id, the writing device's id, its Lamport counter and the body's unencrypted header: the format version, the
class (`Settings`, or `Secret` with its `Access` rule, see Secrets and the user's presence), how
the key is protected, the key generation, the `Scope` and the
versions the item version replaces (see Merging versions). A body moved to another item or version,
or with a changed header, does not open.

A `Scope` is `AllDevices`, `Devices` (1 to 16 device ids, written in ascending order) or
`ThisDevice`, which must name the device that writes the item. The item key is protected in one of
two ways:

- `seal_under_vault_key` seals the item key in the body under a key derived from the `VaultKey`.
  Its scope is always `AllDevices`, and its entry carries the zero wrap-set hash and no wrap
  records.
- `seal_wrapped` leaves the key out of the body, and `wrap_to_scope` wraps it with `craft-keywrap`
  to each device of the scope and, unless the scope is `ThisDevice`, to the recovery key. Each
  `WrapRecord` names the vault, item, generation, recipient and writer, holds the 1,274-byte wrap,
  and is signed by the writer, 1,409 bytes in all. The entry carries their `wrap_set_hash`, which
  does not depend on their order. The records are kept apart from the log in a `WrapStore`, which
  holds one set per item version and finds it by the item and that hash.

`wrap_to_scope` takes every recipient key from the log: device wrap keys from verified device-add
entries, and the recovery key from the recovery-key entry the vault was created with. It refuses a writer whose signing
key is not the one the log holds for it, a device the log does not hold, and a scope that leaves
the device when the vault has no recovery key.

`open_item` calls `check_wraps` before it opens anything. `check_wraps` refuses more than 17
records before it hashes or reads any of them, records that do not hash to the entry's wrap-set hash, records for another vault, item, generation or writer, a bad
signature, a repeated recipient, a wrap whose header names another vault, recipient, subject or key
than the log holds for its recipient, a `ThisDevice` scope that names another device than the
entry's, and recipients that do not match the scope. For `AllDevices` every device added before the
entry needs a wrap. The recovery wrap must be made to the vault's recovery key, and it is required
exactly when the scope leaves the device. An `AllDevices` item wrapped before a device add that
lands ahead of its entry is missing that device's wrap; the outbox stops before such a draft (see
Outbox).

A narrowing gives the item a new generation with a new item key; `Scope::removed_by` lists the
devices it leaves out, and `WrapStore::remove_recipient` deletes their records from every set of
every generation. A set that loses a record no longer matches its entry, so the versions written
with wrap sets before the narrowing are no longer readable from the store. Deleting records does
not reach versions sealed under the vault key, which still open with the vault key, or item keys a
device already unwrapped and kept.

The caller passes the vault's epoch to the writer and the oldest accepted epoch to the opener, and
`craft-keywrap` refuses wraps from an earlier epoch. Vault keys, item keys and opened content are
zeroed when dropped, and their `Debug` forms show none of them.

## Secrets and the user's presence

A `Secret` item carries an `Access` rule in its header:

- `Presence`, the rule new secret items take: every use needs the user's presence.
- `Grace(ms)`: a use needs the user's presence, or a confirmation of it for the same item less than
  `ms` milliseconds earlier. The period is 1 ms to 15 minutes (`MAX_GRACE_MS`).
- `Unattended`: the item opens without the user's presence. It is meant for items used on every
  call, such as login sessions and the keys of a project's memory and conversations. The crate
  accepts the rule on any secret; the caller that writes a secret checks that its item is one of
  these.

A settings item's class takes 1 byte of the header. A secret's takes 6: the class, the rule and a
4-byte grace period, which is zero unless the rule is `Grace`. The sealing functions refuse a grace
period of 0 or over 15 minutes as `BadGrace`, and `read_item_header` refuses an unknown rule, a
period on a rule that has none, and a period outside those bounds. The content's authentication
tag and the entry's signature cover the rule, so a body whose rule was changed does not open, and
every device that holds the log, and a back end, can read each version's rule.

`open_item` refuses a secret whose rule is `Presence` or `Grace` with `PresenceNeeded`.
`open_secret` opens it with a `Grant` for that entry; it refuses a grant given for another entry,
as `GrantNotForEntry`, before it checks or opens anything. A grant names the entry's hash, which
covers the vault, the item and the version. It cannot be copied or built outside the crate, and
`open_secret` takes it, so each grant opens one version once.

A `PresenceGate` gives grants. For each item of each vault it keeps a record of the newest version
it has recorded and the item's grace period, so a confirmation for one vault's item does not
open another vault's item with the same id. It does no I/O and reads no clock: the caller asks for
the user's presence (Touch ID, Windows Hello or a passphrase) and passes the time in milliseconds
by its own clock.

The newest version has the higher Lamport counter. With equal counters, the lower device id is
newer, as in `ItemVersions::current` and `MergeRule::LastWriter`. The same device id and counter
name the same version, so it is not older than itself.

- `PresenceGate::admit` gives a grant without asking for presence: for a settings item, an
  `Unattended` secret, or a secret within its grace period that is not older than the newest
  recorded version of the item. Otherwise it returns `PresenceNeeded`. A secret that needs
  presence gets a record with no period even before its first confirmation, if capacity allows.
  Settings and unattended secrets get no new record.
- `PresenceGate::confirm` gives a grant after the caller has confirmed the user's presence for the
  item. For a version not older than the recorded one, a `Grace` secret starts the item's grace
  period, replacing an earlier one, and a `Presence` secret ends any period the item had. Both
  record the version. Settings and unattended secrets update only an existing record, keeping
  its period. A confirmation for an older version starts no period and leaves the record as it was.
- `PresenceGate::end` ends the period of one vault's item and drops its record, and
  `PresenceGate::end_all` drops every record, as the caller does when the vault locks, the device
  sleeps or the user changes.

Using an item does not extend its period. The rule of each newer version the gate is given
applies to the item's period from then on:

- a version with a shorter grace period shortens the period, for that version and every later one;
- a version given after its own shorter grace period has passed ends the period;
- a version that needs presence on every use ends the period, so neither an earlier version nor a
  later one that loosens the rule again opens without the user's presence;
- a version with a longer grace period does not extend the period.

A secret that needs presence and is older than the recorded version opens only after a confirmation
of the user's presence. On admission, a time before the confirmation or at or after the period's
end ends the period before the version is checked, even when an older version is refused. Moving
the clock back and forward again does not reopen the period. Both functions refuse an entry that
is not an item entry or whose body is not a sealed item.

The gate keeps records for at most `GRACE_CAPACITY` (256) items by default, or the capacity given
to `PresenceGate::with_capacity`. A full gate drops records in this order, by the time of the
admission or confirmation: records whose period has ended, the earliest end first, then records
without a period, then the running period that ends first. Admission never drops a running
period. If every record has one, it adds nothing and still returns `PresenceNeeded`. Losing a
record also loses its version history and grace period. With a capacity of 0 the gate keeps no
record.

A grant is not bound to a time. The caller opens the entry as soon as it has the grant, and asks
the gate again for a later use.

`Class::loosened_by` tells whether a new version can be used with less of the user's presence than
the current one: a secret that becomes settings, a secret that becomes `Unattended`, a `Presence`
secret that gets a grace period, or a longer grace period. The caller asks for the user's presence before it writes such a
version.

A grant reads at most 752 bytes of the body (the header, the sealed item key and the nonce) and
looks up the item in the gate's records. Adding a new record when the gate is full walks its
records at most once.

## Merging versions

Devices that write one item without seeing each other's versions leave it with more than one
current version. A writer names the versions its new version replaces in a `Basis`, which it
passes in the `ItemContext` it seals with. A basis names at most 16 versions, each by its device id
and Lamport counter. The sealed body's header carries the basis unencrypted, after the scope, as a
count byte and 24 bytes per version in ascending order. The content's authentication tag and the
entry's signature cover it, and every device that holds the log can read it with
`read_item_header`, including devices outside the item's scope. A back end therefore sees which
versions of an item each version replaces, as it sees each entry's device and counter.
`read_item_header` refuses more than 16 versions before reading them, and versions that are not in
ascending order or repeat.

`ItemVersions` tracks one item. `ItemVersions::apply` takes each version in log order, reads its
basis from the body's header, and removes the versions the basis names and every earlier version
from the same device, so it holds at most one current version per device. It refuses an entry that
is not an item entry, holds another item or is not in the log; a body that is not a sealed item; an
entry that is not later in the log than the versions already applied; a counter of zero, or one not
higher than the same device's earlier version or than every version the basis names; and a counter
more than one past every version applied before it, which no writer could have taken from the log.
A refused version changes nothing. Naming a version that has not been applied yet has no effect, so
a version written later stays current.

The caller applies every version of the item, including versions this device cannot open, such as
versions written after a narrowing left the device out. Every device that holds the log therefore
refuses the same versions and keeps the same current versions. A current version that this device
cannot open stays current; the caller shows the item as not readable on this device.

`ItemVersions::basis` and `ItemVersions::next_counter` give the basis and counter for this device's
next version; writing with that basis replaces every current version and ends a conflict. When
the device's outbox already holds a version of the item, the caller passes that version's counter
to `next_counter`, which returns one more than the higher of it and every counter applied.

The caller maps each item kind to a `MergeRule`, and `ItemVersions::resolve` applies it:

- `LastWriter`: the version with the higher counter, ties broken by the lower device id.
- `KeepBoth`: every current version, and the item is in conflict while it has more than one.
- `PerField`: every current version, in an order that is the same on every device. The caller
  reads each version's fields as `Stamped` values, each with the time it was set or ended, and
  passes them in that order to `merge_fields`. Each field takes the value with the latest stamp; with
  equal stamps, the value from the version listed first wins.

Replaced versions stay in the log. Applying a version reads at most 752 bytes of the body (the header,
the sealed item key and the nonce) and costs at most 16 removals from a map of at most 16 versions. `merge_fields` costs one map
lookup and at most one insertion per field of each version.

## Deletes, tombstones and checkpoints

`EntryDraft::delete` writes a delete entry for an item. Its body is an 8-byte bound, and it deletes
every version of the item at a sequence below the bound. The log accepts a delete only when the
bound is at least 1 and at most the delete's own sequence, and its counter and wrap-set hash are
zero. `ItemVersions::apply` takes a delete in log order: it removes the current versions below the
bound and keeps each writer's latest counter, so a later version of the item still needs a counter
past every deleted one. After a delete, the caller removes each deleted version's wrap set with
`WrapStore::remove_set` when no kept version carries the same wrap-set hash.

A deleted version's body and wraps can be removed, but its header and signature stay as a
`Tombstone` (240 bytes), whose hash is the entry's hash, so the chain still verifies. A tombstone
has no body, and so no basis, and a tracker never applies one: a device that replays the log past a
tombstone starts its trackers from a checkpoint instead.

A `Checkpoint` records the log at one entry: the vault, the entry's sequence and hash, the vault's
device-add and recovery-key entries, and for every item with a version or a delete the delete
bound, each writer's latest counter, and the current versions with their sequences, entry hashes
and wrap-set hashes. `Checkpoint::build` makes it from the log and the item trackers at the head;
it refuses an empty log, a tracker that has applied an entry past the head, and two trackers of one
item. A
device writes one every `CHECKPOINT_INTERVAL` (10,000) entries, or when the user asks. Every device
that holds the same log and tracks the same items builds the same checkpoint byte for byte, so a
second device builds its own, compares the two, and signs with `Checkpoint::sign` only when they
are equal. A `CheckpointSignature` (82 bytes) is a device id and an Ed25519 signature over the
checkpoint's BLAKE3 digest; the digest and the signature each use their own context string.

`Checkpoint::verify` checks a checkpoint for a new device. It takes an `Enrollment`: the vault's
first device and its key, the enrolling device and its key, and the enrolling device's head, all
from the enrollment code and the fingerprint the user confirmed, not from a back end. It refuses
more than 16 signatures before checking any. It replays the device-add and recovery-key entries as
the log accepts them, starting from the first device adding itself: the recovery key is still
accepted only at sequence 1, entries at consecutive sequences must chain, and an entry at the
checkpoint's sequence must have the checkpoint's hash. A current version's entry hash must match
any key entry, checkpoint head or other current version at the same sequence. Every writer an
item's state names must be a device those entries add. The checkpoint must be at or before the
enrolling device's head, with the head's hash where it holds one at that sequence. A key entry that
adds the enrolling device must add it with the enrollment's key, and no other device may have that
key. The enrolling device must have signed, checked with the enrollment's key, and at least
`MIN_CHECKPOINT_SIGNERS` (2) different devices must have signed in all, each other one a device the
key entries add. The enrolling device signs only the checkpoint it builds from its own log, so a
device whose key was stolen cannot add a device of its own in a checkpoint's key entries and sign
with both, unless the stolen key is the enrolling device's own: key entries at sequences that are
not next to another key entry are not tied to the chain, so the holder of that key can sign a
device-add placed at such a sequence. The result is a `VerifiedCheckpoint`.

`Checkpoint::verify_with_log` checks a checkpoint for a device that holds a log, against that log:
the same checks of the key entries, current versions and writers from the log's first device, and
every key entry before the log's length must be the entry the log holds at that sequence, and each
current version and the checkpoint's head must have the hash the log holds at its sequence, when
the log holds one there. A signature counts only when the log adds
its device; one from a device that only the checkpoint adds is checked and not counted, and at
least 2 must count.

`Log::from_checkpoint` starts a log at a verified checkpoint's entry. It holds the hashes of the
key entries and current item versions before that entry, so `check_wraps` and `open_item` can check
and open fetched current versions with valid bodies, wraps and keys. `Log::accept` returns
`AlreadyHeld` for those entries and refuses a different hash at a recorded sequence as a fork.
Other entries before the checkpoint are refused as `BeforeStart`. `Log::compare` reports a head
before the start as behind unless its hash conflicts with a recorded hash. `HeadBook::report`
reports those conflicts as forks; a head before the start never confirms the view or counts as
ahead. For a checkpoint from `Checkpoint::verify`, the entry the log takes at the enrolling
device's head must have the head's hash, and `Log::holds` tells when the log has reached it.
`ItemVersions::from_checkpoint` starts a tracker from the checkpoint's state of
one item, on a log that holds the checkpoint's entry; it then takes the entries after it. It refuses
a checkpoint before the start of a log that started from a later checkpoint.
`ItemVersions::all_from_checkpoint` starts the trackers of every item the checkpoint holds with one
check of the checkpoint against the log. On a log
that started from that checkpoint, holding its entry is enough. On any other log, the checkpoint
must also pass the check `Log::accept_tombstone` makes, described below; otherwise it returns
`CheckpointNotForLog` with the log's `Fork` or `CheckpointSigners` error.

A device that is behind a delete takes tombstones with `Log::accept_tombstone`, which needs a
verified checkpoint of the same vault and first device. However the checkpoint was verified, it
checks it against its own log as `Checkpoint::verify_with_log` does: every key entry before the
log's length must be the entry the log holds, each current version and the head must have the hash
the log holds at its sequence, and, unless the log started from that checkpoint, at
least 2 of the devices whose signatures counted must be devices the log adds, each with the key its
signature was checked with. Otherwise it refuses
the tombstone with `Fork` or `CheckpointSigners`. It accepts a tombstone only of an item
version that a delete removed before the checkpoint's entry, at the next sequence of the log, and
signed by a device the log holds. For every checkpoint a tombstone is given with, also one the log
already holds, the entry the log takes at the sequence of each key entry, current version and head
the checkpoint records must have the checkpoint's hash for it; when the log is already past one, it
must hold that hash. A checkpoint that records another hash at a sequence than the log holds or
already expects there is refused with `Fork`. The device then starts its trackers from
the checkpoint. A vault with one device cannot make a checkpoint that verifies, so back ends keep
the bodies of a single-device vault.

## Byte forms

`Entry`, `EntryDraft` and `SignedHead` each have `to_bytes` and `from_bytes`. `WrapRecord`,
`Tombstone`, `Checkpoint` and `CheckpointSignature` have both as well. Each current-version record
in a checkpoint holds a 16-byte device id, an 8-byte counter, an 8-byte sequence, the 32-byte
entry hash and the 32-byte wrap-set hash. `Checkpoint::from_bytes`
refuses a key-entry count of 0 or over 17, a key entry over the longest device add, an entry of
another kind or vault, items out of id order, more than 16 counters or current versions in an item,
a zero counter, a current version that is not its writer's latest or lies past the checkpoint or
below the delete bound, and an item with neither a counter nor a delete. `read_item_header` reads
a sealed body's header after checking the whole body's
form; it refuses an unknown format version, class, access rule or key protection, a grace period
that is not in its one written form or bounds, a scope or basis that is not
in its one written form, and a body under the vault key whose scope is not `AllDevices`. Integers are big
endian. Each decoder reads one record, refuses trailing bytes, an unknown format version or entry
kind, and a body over 64 KiB before reading it, and `Entry::from_bytes` refuses a body that does
not match the header's body hash. Signatures are checked by the log and the head book, against
keys they have verified.

## Tests

`cargo test -p craft-vault` runs the unit tests, the multi-device tests, the item key and scope
tests, the secret and presence tests, the merge tests, the checkpoint and tombstone tests and the hostile-input sweep of every
decoder. The fuzz target in `fuzz/` decodes entries, drafts, heads, item headers, wrap records,
tombstones, checkpoints and checkpoint signatures, feeds entries to a log and checks checkpoints:

```sh
cd fuzz && cargo +nightly fuzz run decode
```

## License

MIT OR Apache-2.0.
