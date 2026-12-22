# craft-vault-relay

`craft-vault-relay` holds the protocol between the clients of an end-to-end encrypted vault and a
relay service that stores and forwards the vault's ciphertext. The relay sees ids, sizes, hashes,
times and signed requests, and never a key that opens an item.

`craft-vault-relay` holds the relay's per-vault state machine as well. The crate does no I/O,
reads no clock and builds for `wasm32-unknown-unknown`, so a client, a relay running in a Wasm host
and the tests use the same code.

## Routes

`Route::parse` reads a request's method and path, and `Route::path` writes them. Every path starts
with the protocol version and the vault id:

| Method | Path | Operation |
|--------|------|-----------|
| `POST` | `/v1/vaults/<vault>/entries` | append an entry to the log |
| `GET` | `/v1/vaults/<vault>/entries/<after>` | read the entries after the first `<after>` |
| `GET` | `/v1/vaults/<vault>/heads` | read the published heads |
| `POST` | `/v1/vaults/<vault>/heads` | publish this device's signed head |
| `GET` | `/v1/vaults/<vault>/devices` | read the device list |
| `PUT` | `/v1/vaults/<vault>/objects/<hash>` | upload a sealed object |
| `GET` | `/v1/vaults/<vault>/objects/<hash>` | download a sealed object |
| `PUT` | `/v1/vaults/<vault>/wraps/<item>` | store an item's key wraps |
| `GET` | `/v1/vaults/<vault>/wraps/<item>` | read an item's key wraps |

`<vault>` and `<item>` are 16 random bytes written as 32 lowercase hexadecimal digits. `<hash>` is
the BLAKE3 hash of the sealed object, as 64 digits. `<after>` is the number of entries the
client already holds, which is the position, counted from 0, of the first entry returned, as a
decimal number without leading zeros. `Route::parse` accepts only this form, and a path longer
than 256 bytes, a protocol version other than 1, or a method the endpoint does not take is refused
with its own `RouteError`. A version is a decimal `u16` without leading zeros; any other text in
its place, such as `v01` or `v65536`, is refused as `NotFound`.

## Signed requests

Each device signs every request with its Ed25519 key. The signature covers the protocol version,
the environment id (`prod` or `staging`), the host, the method, the path, the BLAKE3 hash of the
body, the time in seconds, the device's request counter and the device id. The request carries
the device id, time, counter and signature in one header value:

```text
CraftVault device=<32 hex digits>,time=<seconds>,counter=<n>,signature=<128 hex digits>
```

```rust
use craft_vault_relay::{Authorization, DeviceId, Endpoint, Environment, Request, Route, VaultId, Verifier, body_hash, frame, sign};
use ed25519_dalek::SigningKey;

let key = SigningKey::from_bytes(&[7; 32]);
let device = DeviceId::from_bytes([1; 16]);
let route = Route::new(VaultId::from_bytes([2; 16]), Endpoint::Append);
let body = frame::join([&b"sealed entry"[..]]);

// The device signs the request with its next counter.
let request = Request { environment: Environment::Staging, host: "vault.example", route: &route, body_hash: body_hash(&body) };
let header = sign(&key, device, &request, 1_700_000_000, 1).unwrap().header_value();

// The relay reads the header, finds the device's key in the vault's device list, and checks the
// request against its own clock and the last counter it stored for the device.
let auth = Authorization::parse(&header).unwrap();
let verifier = Verifier::new(Environment::Staging, "vault.example").unwrap();
assert!(verifier.check(&route, &body, &auth, &key.verifying_key(), 1_700_000_030, 0).is_ok());
```

`Verifier::check` refuses, in this order, a body longer than 1 MiB, a signature that does not
match, a time more than 300 seconds from the relay's clock, and a counter that is not higher than
the last one the relay stored for the device. A request with a bad signature gets the same error
whatever its time and counter. `check_body_len` checks only the body's length, so a relay can refuse
a large body before it looks the device up, and the answer is the same for every device id. A
request signed for one environment or host fails at another. The relay stores the counter of each
accepted request in the same transaction as its effect, so a replayed request is refused after a
restart too.

## The relay's state machine

`Relay::handle` takes a request the service received, checks it with `Verifier::check` against the
vault's device list, the relay's `Clock` and the device's stored counter, and carries it out on a
`RelayStore`. `Relay::create` starts a vault from its first entry, which enrolls the device that
signed it. The relay keeps nothing between requests, so any number of relays can serve one store.

`RelayStore` is an async trait whose futures need not be `Send`, so that a store backed by a Wasm
host's storage implements it as it is. Each of its calls is one transaction. An append checks
every entry first, then asks the store to append them only if the log's head is still the one
they follow, so two appends that race between their awaits never fork the log: the second is
refused with `RelayError::NotHead` and the current head. Every call that changes a vault stores
the request's counter in the same transaction, and refuses a counter that is not higher than the
stored one, so a request is carried out once even when its replay arrives while it is in flight.
The counter is checked before the head, so a replayed append is refused as a replay (401).
A read of key wraps stores the request's counter before it fetches the wraps, so a read answered
with 404 has stored its counter, and the same request sent again is refused.
`MemoryStore` keeps vaults in memory.

The relay does not define the log's entries. An `EntryFormat` reads an entry's vault, position,
previous hash, hash, signing device and the device it enrolls, if any, and checks its signature;
the rest of the entry stays opaque. An append holds 1 to 32 entries signed by the device that sends
it. An entry that enrolls a device adds it to the device list in the same transaction, up to 16
devices. Its key must be a valid Ed25519 public key in its canonical encoding, in the prime-order
subgroup and not the identity, and not held by another device. Clients do not trust the device list
the relay serves; they take keys only from the device-add entries they verify themselves.

| Endpoint | Body | Reply |
|----------|------|-------|
| append | 1 to 32 entries as a list of records | the new head: its length as a big-endian `u64`, then its hash |
| read | empty | the entries from the position in the path on, at most 1,000 and 1 MiB unless the first alone is longer |
| publish head | the device's signed head, 1 to 512 bytes | 204 |
| heads | empty | one record per device that published a head: its id, then the head |
| devices | empty | one record per device: its id, then its key |
| store wraps | the item's key wraps, 1 to 64 KiB | 204 |
| read wraps | empty | the wraps, or 404 |

Object uploads and downloads are refused with 501. A list of records is each record's length as a
big-endian `u32`, then its bytes (`frame::split` and `frame::join`). `RelayError::status` gives
the HTTP status of each refusal: 413 for a body over 1 MiB, whatever device it names; 401 for a
request that is not signed by a device the vault has enrolled, whether or not the vault exists, and
for a stale time or a replayed counter in a request that is; 409 for an append after another one
moved the head; 503 when the store fails. A request that is not signed by an enrolled device gets
`RelayError::UnknownDevice` in every case, after the same signature check, so it does not show
which vaults and devices exist.

The relay bounds each request, not what a vault keeps. It does not limit the length of a log or the
number of items with key wraps, and it never deletes either. `MemoryStore` sets no limit on them. A
service whose vaults share storage needs a store that limits each vault's size and fails the call
that would pass the limit; the client gets that as 503.

## Fuzzing

`fuzz/` holds a `cargo fuzz` target for each parser, `route`, `authorization` and `frame`, in a
workspace of its own:

```sh
cd fuzz
cargo +nightly fuzz run route
cargo +nightly fuzz run authorization
cargo +nightly fuzz run frame
```

## License

MIT OR Apache-2.0.
