# craft-accounts

`craft-accounts` holds the per-account state of an app that sends model calls through any number of
accounts at any number of chat providers, the rules that merge that state across devices, the
rules that match a sign-in to a saved account, and the order in which a call tries the accounts.

The crate does no I/O and starts no threads. Every function takes the current time as an argument.

## State

Each account has two parts.

`SyncedState` holds the account-wide facts, which every device that uses the account keeps a copy
of:

| Field | Meaning | Merge across devices |
|-------|---------|----------------------|
| account mark | a limit on every meter until a time | the record (mark, end or expired mark) with the later stamp wins |
| meter marks | a limit on one meter until a time | per meter, the record with the later stamp wins |
| limit kind | usage limit or rate limit | follows the winning mark |
| on or off | the user's switch | the edit with the later position wins; with equal positions, off |

Each mark carries the server time of the reading or error that set it, and each end record the
server time of the event that ended it. With equal stamps a mark wins over an end. The merge is
commutative, associative and idempotent, so devices that exchange copies in any order reach the same
state. An end that one device saw (an early reset, for example) ends the mark on every device, and
a reading that arrives out of order does not undo a newer one.

The limit in effect for a call is the latest of the account mark and the marks of the meters the
call draws on. A mark whose time has passed is not a limit. `SyncedState::prune` turns such marks
into expired records, which keep the mark's stamp and end time and win over the mark itself, so
merging a copy from a device that still holds that mark or an older one changes nothing. A mark with
a later stamp, or with the same stamp and a later end time, still wins over an expired record.

`DeviceState` holds the facts about this device's sign-in, which never leave the device: whether it
holds the login session, whether the session needs a new sign-in ("reconnect needed"), and when the
account was last given to a new conversation.

`AccountState::usable` is true when the account is on, this device can call with it, and no limit is
in effect for the call's meters.

Functions that record a change return whether the state changed, so a caller saves only when
something did.

## Identity

`IdentityKey` is built only from the identifiers a provider returns at sign-in: the user or account
id and, where the provider has one, the organization or workspace id. It is never built from a token
or from an email address alone. `match_sign_in` decides whether a finished sign-in replaces a saved
account's login session, is a new account, or needs the user to choose:

- A sign-in whose identity equals a saved account's is that account.
- A sign-in with an identity that matches no account, while the provider has accounts saved without
  one, lists those accounts for the user to choose from.
- A sign-in without an identity lists every account of the provider, when it has any.
- Anything else is a new account.

## Order

`order` lists the accounts of a binding in the order a call tries them, for the call's meters at a
given time. A binding has one of four modes:

| Mode | Order |
|------|-------|
| `Binding::Ordered` | the conversation's sticky account if it is available, then the other available accounts in list order, then the limited accounts by soonest reset |
| `Binding::Balanced` | the sticky account if it is available, then the available accounts by when each was last given to a new conversation on this device (an account never given counts as the oldest), then the limited accounts by soonest reset |
| `Binding::Single` | only the first account in the list |
| `Binding::Pinned` | only the one account the binding names |

An account is available when no limit is in effect for the call's meters. Ordered and balanced
orders leave out every account that is off, not signed in on this device, needs a new sign-in on
this device or has no state, and take an account listed twice at its first position. Ties keep
list order. When no account is left, `order` returns `Unavailable::NoAccount`.

Single and pinned bindings never fall back to another account. When their account has no state, is
not signed in on this device, needs a new sign-in or is off, `order` returns the matching
`Unavailable` value, so the caller can offer Sign in or Turn on. When more than one applies, the
result is the first of `Missing`, `SignedOut`, `ReconnectNeeded` and `Off`. An empty single list
gives `Unavailable::NoAccount`. A limited account is still returned, with its limit, so the caller
can wait out a brief limit or report a lasting one with its reset time.

The caller records the account it gives to a new conversation with `DeviceState::given_at`, which
the balanced mode reads.

## Cost

`SyncedState::limit` does not allocate: it looks up each of the call's meters in a sorted map.
Recording a limit for a meter allocates one map entry the first time the meter is seen and replaces
it in place after that. For a list of n accounts, an ordered or balanced `order` call allocates
its result and a hash set of the account ids it has seen, hashes each id once, calls the caller's
`state` function once per distinct id, and sorts the usable accounts once, so its time grows as
n log n. A single or pinned call looks up one account and allocates a result of one entry.
`cargo bench -p craft-accounts` prints the time per operation.

## Tests

`tests/it` covers the state, identity and order rules, and a hostile-input sweep on `craft-testkit`
over every identifier constructor and `IdentityKey::new` (`CRAFT_HOSTILE_DIVISOR` runs a fraction
of it). `fuzz/` holds the fuzz target `ids`. Run it with `cargo fuzz run ids` from this folder,
with a nightly toolchain on Linux or macOS.

## License

MIT OR Apache-2.0.
