# craft-vault

The log of an end-to-end encrypted vault that several devices share: signed entries in one hash
chain, signed heads that show rollback, forks and withheld entries, an outbox of writes that no
back end has accepted yet, and the per-item keys and sync scopes that items are sealed with. The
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
bodies.

`Log::compare` tells how another log's head relates to this one: the same, ahead, behind (a back
end that shows it has rolled back or is withholding entries), or forked.

## Heads

A `SignedHead` is a device's signed statement of its last entry and the time. A `HeadBook` holds
the heads of one vault, and refuses a head or a log of another. `HeadBook::record`
checks a head against the device's key in the log and keeps the newest one from each device. A
head that names a later entry replaces the kept one; a head that names the same entry replaces it
when its time is later, or when the kept head's time is more than 5 minutes ahead of this device's
clock, so a device whose clock ran ahead can confirm views again once it is corrected. The book
stores heads stamped more than 5 minutes ahead beside a kept head of the same entry whose time
is at most 5 minutes ahead, so a copy of an old head that arrives again does not undo a correction.
It stores up to 16 such heads per device (`MAX_DEFERRED_HEADS`), in whichever order they arrive,
and drops the one with the earliest time past that count. Each head stamped ahead counts once it
is at most 5 minutes ahead of this device's clock. When two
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
`Outbox::replace_wrap_set`, which keeps the draft's place and body. Items under the vault key and
items scoped to a list of devices or to one device are never stale.

## Item keys and sync scopes

Every version of an item is sealed with XChaCha20-Poly1305 under the item's own 32-byte `ItemKey`,
with a random 24-byte nonce from the caller's `CryptoRng`. The associated data covers the vault id,
the item id, the writer's Lamport counter and the body's unencrypted header: the format version, the
class (`Settings` or `Secret`), how the key is protected, the key generation, the `Scope` and the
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
before the narrowing are no longer readable from the store.

The caller passes the vault's epoch to the writer and the oldest accepted epoch to the opener, and
`craft-keywrap` refuses wraps from an earlier epoch. Vault keys, item keys and opened content are
zeroed when dropped, and their `Debug` forms show none of them.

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

Replaced versions stay in the log. Applying a version reads at most 747 bytes of the body (the header,
the sealed item key and the nonce) and costs at most 16 removals from a map of at most 16 versions. `merge_fields` costs one map
lookup and at most one insertion per field of each version.

## Byte forms

`Entry`, `EntryDraft` and `SignedHead` each have `to_bytes` and `from_bytes`. `WrapRecord` has
both as well, and `read_item_header` reads a sealed body's header after checking the whole body's
form; it refuses an unknown format version, class or key protection, a scope or basis that is not
in its one written form, and a body under the vault key whose scope is not `AllDevices`. Integers are big
endian. Each decoder reads one record, refuses trailing bytes, an unknown format version or entry
kind, and a body over 64 KiB before reading it, and `Entry::from_bytes` refuses a body that does
not match the header's body hash. Signatures are checked by the log and the head book, against
keys they have verified.

## Tests

`cargo test -p craft-vault` runs the unit tests, the multi-device tests, the item key and scope
tests, the merge tests and the hostile-input sweep of every decoder. The fuzz target in `fuzz/`
decodes entries, drafts, heads, item headers and wrap records and feeds entries to a log:

```sh
cd fuzz && cargo +nightly fuzz run decode
```

## License

MIT OR Apache-2.0.
