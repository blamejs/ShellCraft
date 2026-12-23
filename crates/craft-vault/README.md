# craft-vault

The log of an end-to-end encrypted vault that several devices share: signed entries in one hash
chain, signed heads that show rollback, forks and withheld entries, and an outbox of writes that no
back end has accepted yet. The crate does no I/O and reads no clock, and it compiles for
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
entry added. A device-add entry must name a new device id and a new, usable key, which is a point of
the prime-order subgroup other than the identity, and a vault holds at most 16 devices. An entry the
log already holds is reported as `AlreadyHeld`; a different entry at a held sequence is a fork. The
log keeps 32 bytes per entry, the entry hashes, and not the bodies.

`Log::compare` tells how another log's head relates to this one: the same, ahead, behind (a back
end that shows it has rolled back or is withholding entries), or forked.

## Heads

A `SignedHead` is a device's signed statement of its last entry and the time. A `HeadBook` holds
the heads of one vault, and refuses a head or a log of another. `HeadBook::record`
checks a head against the device's key in the log and keeps the newest one from each device. A
head that names a later entry replaces the kept one; a head that names the same entry replaces it
when its time is later, or when the kept head's time is more than 5 minutes ahead of this device's
clock, so a device whose clock ran ahead can confirm views again once it is corrected. A head for the
same entry whose time is that far ahead does not replace a kept head whose time is not. When two
heads of one device name different entries, in whichever order they arrive, the one that names the
earlier entry must not have the later time; otherwise the head that arrives second is refused as
`WentBack`. The check is skipped when that later time is more than 5 minutes ahead of this
device's clock. A head that names another entry than the kept head at one sequence is refused as
`Conflict`, and the device is listed as forked for every log after that.

`record` compares the head and the kept one with the log, also when it then refuses the head as
`WentBack`. When either names an entry the log holds with a different hash, `HeadBook::report` lists
the device as forked for that log from then on, whatever is recorded later, and its heads confirm
nothing. When the differing head is the one that names the earlier entry and the head is not refused,
`record` returns `Forked` and the book keeps the head that names the later entry. The book holds each
differing head as proof, one for each sequence, and `HeadBook::report` compares every one of them with
the log it is given, so a head that differed from the log it was recorded with is also a fork in any
other log that holds a different hash at its sequence. A head that matches the log, or whose entry the
log does not reach yet, is not held as proof, and is compared with other logs only while it is the kept
head. The book holds up to 8 proofs per device (`MAX_FORK_PROOFS`) and never replaces one. A device
with a differing head at one more sequence, or that signs a head for another entry at the sequence of a
proof, is listed as forked for every log, the log its heads follow included. A new book starts without
what another one knew about forks.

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

A batch ends before a device add that the log would refuse, for example one for a device that another
device added first. When that is the oldest draft, `batch` returns `Refused` with the log's reason,
and `Outbox::discard_oldest` removes the draft so that the ones after it can be sent. When the log is
empty and the oldest draft is not the first device adding itself, the reason is `BadFirstEntry`: the
caller keeps the drafts, accepts the vault's entries into the log, and calls `batch` again.

## Byte forms

`Entry`, `EntryDraft` and `SignedHead` each have `to_bytes` and `from_bytes`. Integers are big
endian. Each decoder reads one record, refuses trailing bytes, an unknown format version or entry
kind, and a body over 64 KiB before reading it, and `Entry::from_bytes` refuses a body that does
not match the header's body hash. Signatures are checked by the log and the head book, against
keys they have verified.

## Tests

`cargo test -p craft-vault` runs the unit tests, the multi-device tests and the hostile-input sweep
of every decoder. The fuzz target in `fuzz/` decodes entries, drafts and heads and feeds entries to
a log:

```sh
cd fuzz && cargo +nightly fuzz run decode
```

## License

MIT OR Apache-2.0.
