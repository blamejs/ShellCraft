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
key, which is a point of the prime-order subgroup other than the identity, and a valid wrap key that
no device and no recovery key in the vault has, and a vault holds at most 16 devices. A recovery-key entry sets the vault's recovery key: its body is one wrap key,
which no device may already have. The log accepts it only as the vault's second entry, at sequence
1, when the vault holds only the first device, so the first device sets the recovery key when it
creates the vault, and no later entry from any device can set or replace it. A vault created
without one has no recovery key. An entry the log already holds is reported as `AlreadyHeld`; a different entry
at a held sequence is a fork. The log keeps 32 bytes per entry, the entry hashes, and not the
bodies, plus its device-add and recovery-key entries, at most 17, which a checkpoint carries.

`Log::compare` tells how another log's head relates to this one: the same, ahead, behind (a back
end that shows it has rolled back or is withholding entries), or forked. A log that catches up with
an entry it knows of from a checkpoint reports a head with another hash at that sequence as forked,
and so does `HeadBook::report`.

## Heads

A `SignedHead` is a device's signed statement of its last entry and the time. A `HeadBook` holds
the heads of one vault, and refuses a head or a log of another. `HeadBook::record`
checks a head against the device's key in the log and keeps the newest one from each device. A
head that names a later entry replaces the kept one. Of the heads that name the same entry, the book
keeps the latest whose time is at most 5 minutes ahead of this device's clock, or the earliest while
every one is stamped later than that, so a device whose clock ran ahead can confirm views again once
it is corrected. The book stores up to 16 other heads stamped that far ahead per device beside the
kept one (`MAX_DEFERRED_HEADS`), in whichever order they arrive, and drops the one with the earliest
time past that count. Each of them counts once it is at most 5 minutes ahead of this device's clock.
When two
heads of one device name different entries, in whichever order they arrive, the one that names the
earlier entry must not have the later time; otherwise the head that arrives second is refused as
`WentBack`. The check is skipped when that later time is more than 5 minutes ahead of this
device's clock. A head that names another entry than the kept head at one sequence is refused as
`Conflict`, and the device is listed as forked for every log after that.

`record` compares the head and the kept one with the log, also when it then refuses the head as
`WentBack`. When either names an entry the log holds, or expects after a checkpoint, with a different
hash, `HeadBook::report` lists
the device as forked for that log from then on, whatever is recorded later, and its heads confirm
nothing. When the differing head is the one that names the earlier entry and the head is not refused,
`record` returns `Forked` and the book keeps the head that names the later entry. The book holds a
differing head as proof when no proof it holds for the device differs from the log, so a caller with
one log needs one proof per device. It holds up to 8 per device (`MAX_FORK_PROOFS`) and never
replaces one. A device that needs one more, or that signs a head for another entry at the sequence of
a proof, is listed as forked for every log. A new book starts without what another one knew about
forks.

The book keeps the key that verified each head. A head that verifies against a log
holding another key for its device than the kept head's is refused as `KeyChanged`, and in
`HeadBook::report` a kept head whose device the log holds with another key is a fork and confirms
nothing. `HeadBook::report` lists the devices whose head forks from the log, the devices ahead
of it, and the devices whose head is past what a back end shows, compares the back end's head with
the log, and says whether another device's head confirms this device's view: it must name an entry
the log holds with the same hash, be less than the given age old (`FRESH_HEAD_MS`, 24 hours, is the
usual value), and be at most 5 minutes ahead of this device's clock. The entry may be any entry of
the log, so a head confirms the entries up to the one it names, which `HeadBook::get` returns. A
vault with one device reports `SingleDevice`, unless the book keeps a head of another device: that log
is an old copy or a fork, and reports `Unconfirmed`. An empty log reports `Unconfirmed` too.

## Outbox

`Outbox` holds this device's writes as `EntryDraft`s, oldest first. It refuses a write past its
bounds (4,096 drafts and 16 MiB by default) and never drops one it holds. `Outbox::batch` signs the
oldest drafts, at most 32 entries and 1 MiB by default, as the entries that follow the log's head.
When a back end refuses a batch because another device appended first, the caller accepts the new
entries into the log and calls `batch` again, which signs the same drafts after the new head. When
a back end accepts entries, the caller accepts them into the log and calls `Outbox::acknowledge`.
When a send ends without an answer, the back end may have accepted some of the batch. The caller
keeps the batch, accepts the back end's new entries into the log, and acknowledges the entries of the
batch that the log now holds (`Log::hash_at` returns the entry's hash at its sequence) before it calls
`batch` again. Otherwise the same drafts are signed and sent a second time. Each accepted entry is
acknowledged once, since `acknowledge` removes the oldest drafts by count.

A batch ends before a device add, a recovery key or a delete that the log would refuse, for example
an add of a device that another device added first, a recovery key after the vault was created, or a
delete whose bound is past its own sequence. When that is
the oldest draft, `batch` returns `Refused` with the log's reason, and `Outbox::discard_oldest`
removes the draft so that the ones after it can be sent. When the log is empty and the oldest draft
is not the first device adding itself, the reason is `BadFirstEntry`: the caller keeps the drafts,
accepts the vault's entries into the log, and calls `batch` again. A log that started from a
checkpoint, or took a tombstone with one, can know of a later entry it has yet to reach (see
Deletes, tombstones and checkpoints). Until the log reaches it, `batch` returns `LogBehind` with that
entry's position and signs nothing, because entries signed after the log's head would fork the
vault's chain.

`batch` also takes the device's `WrapStore`. An item whose scope is `AllDevices` and whose key is
wrapped per device needs a wrap for every device added before its entry, so a draft wrapped before
another device's add arrived, or before an earlier draft in the outbox that adds a device, is stale.
A device add that the log would refuse does not make the drafts after it stale. A draft scoped to a
list of devices or to one device needs a wrap for each of them, so it is stale when the store does
not hold its wrap set. Items under the vault key are never stale. `batch` ends before the first
stale draft and returns `OutboxError::StaleWraps` when that is the oldest one, so it does not sign
an entry that `check_wraps` would refuse for a missing device wrap. `Outbox::stale` lists the stale
drafts with their index, item and the devices they leave out; a draft whose wrap set the store does
not hold leaves out every device of its scope.

Before the caller acts on a stale draft, it compares the draft's scope with the item's current
scope. When the item was narrowed after the draft was sealed, the caller does not restore the
draft's wrap set or wrap its item key again, which would give access to devices that the current
scope leaves out. Once `batch` returns `StaleWraps`, which means that the draft is the oldest one
held, the caller removes it with `Outbox::discard_item`. That call removes every held draft of the
item, so the item's later drafts go with it. Their counters follow the removed one, and without it
`ItemVersions::apply` can refuse them on every device (see Merging versions). The caller seals those
it still wants again, with the basis and counter that `ItemVersions` gives.

For a stale draft scoped to `AllDevices` whose item was not narrowed since, the caller wraps the item key again with
`wrap_to_scope`, keeps the records with `WrapStore::insert`, and passes the hash it returns to
`Outbox::replace_wrap_set`, which keeps the draft's place and body. `wrap_to_scope` wraps only to
devices in the log, so when the missing device is added by an earlier draft in the outbox, the
caller first sends the batch that holds that add, accepts and acknowledges it, and then wraps the
item again against the updated log. A caller that keeps the outbox
across restarts also keeps the item key of every pending draft that is wrapped per device and
scoped to `AllDevices`, stale or not, in the device's key store, never beside the drafts: `ItemKey::to_bytes`
returns the key and `ItemKey::from_bytes` restores it. It also puts the pending drafts' wrap sets that
no narrowing deleted back into the store before it calls `batch`.

## Item keys and sync scopes

Every version of an item is sealed with XChaCha20-Poly1305 under the item's own 32-byte `ItemKey`,
with a random 24-byte nonce from the caller's `CryptoRng`. The associated data covers the vault id,
the item id, the writing device's id, its Lamport counter and the body's unencrypted header: the format version, the
class (`Settings`, or `Secret` with its `Access` rule, see Secrets and the user's presence), how
the key is protected, the key generation, the `Scope` and the
versions the item version replaces (see Merging versions). A body moved to another item or version,
or with a changed header, does not open.

A `Scope` is `AllDevices`, `Devices` (1 to 16 device ids, written in ascending order) or
`ThisDevice`, which must name the device that writes the item. A `ThisDevice` item's entry goes
into the log and the outbox like any other entry, so the chain that other devices sync has no gap.
Its key is wrapped only to the writing device, and the caller keeps that wrap record on the device,
so no other device and no back end can open the item. The item key is protected in one of two
ways:

- `seal_under_vault_key` seals the item key in the body under a key derived from the `VaultKey`.
  Its scope is always `AllDevices`, and its entry carries the zero wrap-set hash and no wrap
  records.
- `seal_wrapped` leaves the key out of the body, and `wrap_to_scope` wraps it with `craft-keywrap`
  to each device of the scope and, unless the scope is `ThisDevice`, to the recovery key. Each
  `WrapRecord` names the vault, item, generation, recipient and writer, holds the 1,274-byte wrap,
  and is signed by the writer, 1,409 bytes in all. The entry carries their `wrap_set_hash`, which
  does not depend on their order. The records are kept apart from the log in a `WrapStore`, which
  holds the records of one vault, one set per item version, and finds a set by the item and that
  hash. `WrapStore::insert` refuses a record for another vault or item.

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

A narrowing gives the item a new generation with a new item key. `Scope::removed_by` lists the
recipients the narrowing removes: devices, and the recovery key when the new scope is `ThisDevice`
and the old one is not. For each of them, `WrapStore::remove_recipient` deletes every set the store
currently holds for the item that contains one of the recipient's records, across all key
generations. A partial set would fail to match its entry's wrap-set hash. The store deletes
the whole set, which prevents anyone from opening that version from the store. `WrapStore::remove_item`
deletes every wrap set the store holds for an item. Versions sealed under the vault key have no
wrap records and still open with the vault key. Deleting sets does not reach item keys that a device
already unwrapped and kept.

The caller deletes the sets only after `ItemVersions::apply` has accepted the narrower version from
the log. On a device that the narrower scope keeps, it first stores that version's own wraps and
opens it with `open_item`. A secret whose rule is `Presence` or `Grace` needs a `Grant` for that
version's entry from the `PresenceGate`, and opens with `open_secret`. If the caller deleted the old
sets sooner, the store could hold no records that open the item. A device that the narrower scope leaves out has no wrap for the new version, so it
deletes its sets without opening it.

When the deletion is interrupted, the caller runs it again. `remove_recipient` also deletes the sets
of versions that were written after the narrower one and give the recipient access again. When the
store holds such a set, the caller calls `WrapStore::restore_removed` instead, with the wrap-set hash
from the entry of each version that the narrowing removes, including a version that another device
wrote without seeing the narrower one.

A version that another device wrote at the same time stays current beside the narrower one, and the
deletion removes its wrap set too when it names a removed recipient. To keep the content, the caller
opens such a version and writes it again with the narrower scope, and waits with the deletion until
the new version meets the same conditions: applied from the log, wraps stored, and opened.

The store remembers each set it deleted records from and each set given to `WrapStore::remove_set`
(see Deletes, tombstones and checkpoints), 48 bytes per set. `insert` refuses those sets,
including copies fetched later. A caller that has not loaded every set for the item uses
`WrapStore::restore_removed` to mark each set the narrowing removes before or instead of loading
it, using the item and the wrap-set hash its entry carries. A caller that keeps the store across
restarts saves `WrapStore::removed_sets` with the records and passes each one to
`WrapStore::restore_removed` when it rebuilds the store.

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
the clock back and forward again does not reopen the period. Both functions take the log and refuse
an entry that is not an item entry, that the log does not hold (`NotInLog`) or whose body is not a
sealed item, and the gate records nothing for it.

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
It also refuses a log that does not hold the last version applied; a caller that replaces its log
with another one starts a new `ItemVersions` and applies the item's versions from the start, or
starts it with `ItemVersions::from_checkpoint` when the new log started from a checkpoint.
A refused version changes nothing. Naming a version that has not been applied yet has no effect, so
a version written later stays current.

The caller applies every version of the item, including versions this device cannot open, such as
versions written after a narrowing left the device out. Every device that holds the log therefore
refuses the same versions and keeps the same current versions. A current version that this device
cannot open stays current; the caller shows the item as not readable on this device.

Any device in the vault can write a version of any item, including an item whose scope leaves the
device out, and that version replaces the versions its basis names on every device. `apply` does not
check the version's wraps or whether its writer held the item key, because devices outside the scope
cannot check them and would keep other current versions. `open_item` refuses such a version when its
wraps or its content do not check. The replaced versions stay in the log, and a device that can open
one of them can write its content again as a new version.

`ItemVersions::basis` and `ItemVersions::next_counter` give the basis and counter for this device's
next version; writing with that basis replaces every current version and ends a conflict. When
the device's outbox already holds a version of the item, the caller passes that version's counter
to `next_counter`, which returns one more than the higher of it and every counter applied. A version
sealed that way can be refused on every device when the held one is dropped instead of sent.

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
past every deleted one. A version that waits in an outbox has no sequence yet, so before the caller
queues a delete it removes the item's pending versions with `Outbox::discard_item`. After a delete,
the caller removes each deleted version's wrap set with `WrapStore::remove_set` when no kept version
carries the same wrap-set hash. The store then refuses that set when a copy is fetched later.

A deleted version's body and wraps can be removed, but its header and signature stay as a
`Tombstone` (240 bytes), whose hash is the entry's hash, so the chain still verifies. A tombstone
has no body, and so no basis, and a tracker never applies one: a device that replays the log past a
tombstone starts its trackers from a checkpoint instead.

A `Checkpoint` records the log at one entry: the vault, the entry's sequence and hash, the vault's
device-add and recovery-key entries, and for every item with a version or a delete the delete
bound, each writer's latest counter, and the current versions with their sequences, entry hashes
and wrap-set hashes. `Checkpoint::build` makes it from the log and the item trackers at the head;
it refuses an empty log, a tracker that has applied an entry past the head or an entry the log does
not hold, and two trackers of one item. The log holds no item ids, so `build` cannot find an item
the caller passed no tracker for, or a tracker that has not applied every entry of its item. A
device writes one every `CHECKPOINT_INTERVAL` (10,000) entries, or when the user asks. Every device
that holds the same log and tracks the same items builds the same checkpoint byte for byte, so a
second device builds its own, compares the two, and signs with `Checkpoint::sign` only when they
are equal. A `CheckpointSignature` (82 bytes) is a device id and an Ed25519 signature over the
checkpoint's BLAKE3 digest; the digest and the signature each use their own context string.

`Checkpoint::verify` checks a checkpoint for a new device. It takes an `Enrollment`: the vault's
id, its first device and that device's key, the enrolling device and its key, the enrolling
device's head, and a `KeyEntryList` of the device-add and recovery-key entries that device's log
holds up to its head, all from the enrollment code and the fingerprint the user confirmed, not from a
back end. `KeyEntryList::of` makes the list from the enrolling device's log: each entry's 8-byte
sequence and 32-byte hash, at most 17 of them. `KeyEntryList::new` makes it from the positions the new
device received; it refuses an 18th position before keeping it, and sequences that are not in
ascending order or repeat. `verify` refuses a checkpoint of another vault as `OtherVault`, and more than 16 signatures before
checking any. It replays the device-add and recovery-key entries as the log accepts them,
starting from the first device adding itself: the recovery key is still accepted only at sequence 1,
entries at consecutive sequences must chain, and an entry at the checkpoint's sequence must have
the checkpoint's hash. No current version may be at a key entry's sequence, and one at the
sequence of the checkpoint's head or of another current version must have the same entry hash. Every
writer an item's state names must be a device those entries add. The checkpoint must be at or before
the enrolling device's head, with the head's hash where it holds one at that sequence. The enrollment's list may hold no
entry after that head. The checkpoint's key entries must be exactly the entries the list holds up to
the checkpoint, with the same sequences and hashes; otherwise `verify` returns the first sequence
that differs as `Fork`. The holder of a stolen device key, the enrolling device's included, therefore
cannot add a device in a checkpoint's key entries. A key entry that
adds the enrolling device must add it with the enrollment's key, and no other device may have that
key. That key must be a point of the prime-order subgroup other than the identity, as in a device-add
entry; otherwise `verify` returns `EnrollerKey`. The enrolling device must have signed, checked with
the enrollment's key, and at least
`MIN_CHECKPOINT_SIGNERS` (2) different devices must have signed in all, each other one a device the
key entries add. The result is a `VerifiedCheckpoint`.

`Checkpoint::verify_with_log` checks a checkpoint for a device that holds a log. It refuses a
checkpoint of another vault as `OtherVault`, and checks the key entries, current versions and writers
from the log's first device. Every key entry before the log's length must be the entry the log holds
at that sequence, a later one must match any hash the log expects there, and the checkpoint must hold
every key entry of the log up to its head. When the log started from a checkpoint verified with an
enrollment, the key entries up to the enrolling device's head must be the ones the enrollment lists.
The hash of the checkpoint's head and each current
version's entry hash must match any hash the log holds or expects at its sequence. A log that started
from a later checkpoint and holds no hash at the head's sequence refuses it as `BeforeStart`. A
signature counts only when the log adds its device; one from a device that only the checkpoint
adds is checked and not counted, and at least 2 must count.

`Log::from_checkpoint` starts a log at a verified checkpoint's entry. It holds the hashes of the
key entries and current item versions before that entry, so `check_wraps` and `open_item` can check
and open fetched current versions with valid bodies, wraps and keys. `Log::accept` returns
`AlreadyHeld` for those entries and refuses a different hash at a recorded sequence as a fork.
Other entries before the checkpoint are refused as `BeforeStart`. `Log::compare` reports a head
before the start as behind unless its hash conflicts with a recorded hash. `HeadBook::report`
reports those conflicts as forks; a head before the start never confirms the view or counts as
ahead. A device whose fork is proved only by heads before the start, at sequences the new log holds
no hash for, is not listed as forked for the new log. For a checkpoint from `Checkpoint::verify`, the
entry the log takes at the enrolling
device's head must have the head's hash, and `Log::holds` tells when the log has reached it. Up to
that head, the log takes a device-add or recovery-key entry only when the enrollment lists it, and at
each sequence the list names it takes only a device-add or recovery-key entry with the listed hash; it
refuses others as `Fork`. A list that names an item or delete entry therefore stops the log at that
entry. A log started from a checkpoint that `verify_with_log` checked with this log keeps the
list. For a
checkpoint from `Checkpoint::verify_with_log`, the new log keeps what the old one knew past the
checkpoint: the entry it takes at each later sequence the old log held or expected a hash at must
have that hash. When the checkpoint is past the old log's head, its two signers vouch for the entries
in between: only its key entries, head and current versions are compared with what the old log held
or expected. A device that wants every entry checked accepts them into the old log instead.
`ItemVersions::from_checkpoint` starts a tracker from the checkpoint's state of
one item, on a log that holds the checkpoint's entry; it then takes the entries after it. A
log that started from a later checkpoint refuses it as `CheckpointNotInLog`, even when it holds the
hash of that entry, since it does not hold every entry in between. On a log
that started from that checkpoint, holding its entry is enough. On any other log, the checkpoint
must also pass the check `Log::accept_tombstone` makes, described below, and the item's current
versions must match the hashes the log holds; otherwise it returns
`CheckpointNotForLog` with the log's `Fork` or `CheckpointSigners` error.
`ItemVersions::all_from_checkpoint` starts the trackers of every item the checkpoint holds. It makes
the check of the checkpoint against the log once, and compares every item's current versions.

A device that is behind a delete takes tombstones with `Log::accept_tombstone`, which needs a
verified checkpoint of the same vault and first device. However the checkpoint was verified, it
checks it against its own log as `Checkpoint::verify_with_log` does, except that a log that has
reached the checkpoint's head does not compare its current versions again: every key entry before the
log's length must be the entry the log holds, and, unless the log started from that checkpoint, at
least 2 of the devices whose signatures counted must be devices the log adds, each with the key its
signature was checked with. Otherwise it refuses
the tombstone with `Fork` or `CheckpointSigners`. It accepts a tombstone only of an item
version that a delete removed before the checkpoint's entry, at the next sequence of the log, and
signed by a device the log holds. When the checkpoint holds a hash at the version's sequence, a key
entry's or a current version's, the tombstone must have that hash, or it is refused as `Fork`. For
every checkpoint a tombstone is given with, also one the log already holds, the entry the log takes
at the checkpoint's sequence must have the checkpoint's hash, and so must the entries it takes at
the sequences of the checkpoint's key entries and current versions. The first tombstone taken with a
checkpoint compares every current version, and the ones that follow with the same checkpoint do not.
When the log is already past the checkpoint, it must hold the checkpoint's hash, and a log that
started from a later checkpoint and holds no hash there refuses the tombstone as `BeforeStart`.
The device then starts its trackers from the checkpoint. A vault with one device
cannot make a checkpoint that verifies, so back ends keep the bodies of a single-device vault.

A device behind a delete counts only the checkpoint signers its own log adds. When a signer was
added after that device's head, it can count fewer than 2: `Checkpoint::verify_with_log` returns
`NotEnoughSigners`, and `Log::accept_tombstone` with a checkpoint verified another way returns
`CheckpointSigners`. The device then cannot take the tombstone or reach the entries after it. A
back end therefore keeps a deleted version's body until the signed head of every device in the
vault names an entry of the chain the checkpoint is on, with the hash the back end holds at that
sequence, at or past the device-add entries of at least 2 of the signers of a checkpoint that covers
the delete. A device that is stuck behind a removed body starts a new log from that checkpoint with
`Checkpoint::verify`. The enrolling device must be one of the checkpoint's signers, and the other
signatures it is given must be from devices that the checkpoint's key entries add, at least 2
signers in all.

## Byte forms

`Entry`, `EntryDraft` and `SignedHead` each have `to_bytes` and `from_bytes`. `WrapRecord`,
`Tombstone`, `Checkpoint` and `CheckpointSignature` have both as well. Integers are big endian. Each
of these decoders reads one record and refuses trailing bytes, an unknown format version or entry
kind, and a body over 64 KiB before reading it, and `Entry::from_bytes` refuses a body that does not
match the header's body hash. Signatures are checked by the log and the head book, against keys they
have verified. An `Enrollment` has no byte form here: the caller writes and reads the enrollment code
and makes the key-entry list from it with `KeyEntryList::new`.

Each current-version record in a checkpoint holds a 16-byte device id, an 8-byte counter, an 8-byte
sequence, the 32-byte entry hash and the 32-byte wrap-set hash. `Checkpoint::from_bytes` refuses a
key-entry count of 0 or over 17, a key entry over the longest device add, an entry of another kind
or vault, items out of id order, more than 16 counters or current versions in an item, a zero
counter, a current version that is not its writer's latest or lies past the checkpoint or below the
delete bound, and an item with neither a counter nor a delete.

`read_item_header` reads a sealed body's header. It refuses a body over 64 KiB before reading it,
an unknown format version, class, access rule or key protection, a grace period that is out of its
bounds or on a rule that has none, a scope or basis that is not in its one written form, a body under the vault key whose scope is not `AllDevices`, and a body too short for its sealed key,
nonce and tag. If the item key is sealed under the vault key, its 24-byte nonce and 48-byte sealed
key follow the header. The content's 24-byte nonce comes next. The reader treats all bytes after
the content nonce as ciphertext, including the 16-byte tag and any appended bytes. `open_item`
authenticates the ciphertext and refuses a changed body.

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
