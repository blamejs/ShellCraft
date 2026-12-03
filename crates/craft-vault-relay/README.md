# craft-vault-relay

`craft-vault-relay` holds the protocol between the clients of an end-to-end encrypted vault and a
relay service that stores and forwards the vault's ciphertext. The relay sees ids, sizes, hashes,
times and signed requests, and never a key that opens an item.

The crate does no I/O, reads no clock and builds for `wasm32-unknown-unknown`, so a client and a
relay running in a Wasm host use the same code.

## Routes

`Route::parse` reads a request's method and path, and `Route::path` writes them. Every path starts
with the protocol version and the vault id:

| Method | Path | Operation |
|--------|------|-----------|
| `POST` | `/v1/vaults/<vault>/entries` | append an entry to the log |
| `GET` | `/v1/vaults/<vault>/entries/<after>` | read the entries after a sequence number |
| `GET` | `/v1/vaults/<vault>/heads` | read the published heads |
| `POST` | `/v1/vaults/<vault>/heads` | publish this device's signed head |
| `GET` | `/v1/vaults/<vault>/devices` | read the device list |
| `PUT` | `/v1/vaults/<vault>/objects/<hash>` | upload a sealed object |
| `GET` | `/v1/vaults/<vault>/objects/<hash>` | download a sealed object |
| `PUT` | `/v1/vaults/<vault>/wraps/<item>` | store an item's key wraps |
| `GET` | `/v1/vaults/<vault>/wraps/<item>` | read an item's key wraps |

`<vault>` and `<item>` are 16 random bytes written as 32 lowercase hexadecimal digits. `<hash>` is
the BLAKE3 hash of the sealed object, as 64 digits. `<after>` is a decimal number without leading
zeros. `Route::parse` accepts only this form, and a path longer than 256 bytes, a protocol version
other than 1, or a method the endpoint does not take is refused with its own `RouteError`. A
version is a decimal `u16` without leading zeros; any other text in its place, such as `v01` or
`v65536`, is refused as `NotFound`.

## Signed requests

Each device signs every request with its Ed25519 key. The signature covers the protocol version,
the environment id (`prod` or `staging`), the host, the method, the path, the BLAKE3 hash of the
body, the time in seconds, the device's request counter and the device id. The request carries
the device id, time, counter and signature in one header value:

```text
CraftVault device=<32 hex digits>,time=<seconds>,counter=<n>,signature=<128 hex digits>
```

```rust
use craft_vault_relay::{Authorization, DeviceId, Endpoint, Environment, Request, Route, VaultId, Verifier, body_hash, sign};
use ed25519_dalek::SigningKey;

let key = SigningKey::from_bytes(&[7; 32]);
let device = DeviceId::from_bytes([1; 16]);
let route = Route::new(VaultId::from_bytes([2; 16]), Endpoint::Append);
let body = b"sealed entry";

// The device signs the request with its next counter.
let request = Request { environment: Environment::Staging, host: "vault.example", route: &route, body_hash: body_hash(body) };
let header = sign(&key, device, &request, 1_700_000_000, 1).unwrap().header_value();

// The relay reads the header, finds the device's key in the vault's device list, and checks the
// request against its own clock and the last counter it stored for the device.
let auth = Authorization::parse(&header).unwrap();
let verifier = Verifier::new(Environment::Staging, "vault.example").unwrap();
assert!(verifier.check(&route, body, &auth, &key.verifying_key(), 1_700_000_030, 0).is_ok());
```

`Verifier::check` refuses, in this order, a body longer than 1 MiB, a signature that does not
match, a time more than 300 seconds from the relay's clock, and a counter that is not higher than
the last one the relay stored for the device. A request with a bad signature gets the same error
whatever its time and counter. `check_body_len` checks only the body's length, so a relay can refuse
a large body before it looks the device up, and the answer is the same for every device id. A
request signed for one environment or host fails at another. The relay stores the counter of each
accepted request in the same transaction as its effect, so a replayed request is refused after a
restart too.

## Fuzzing

`fuzz/` holds a `cargo fuzz` target for each parser, `route` and `authorization`, in a workspace
of its own:

```sh
cd fuzz
cargo +nightly fuzz run route
cargo +nightly fuzz run authorization
```

## License

MIT OR Apache-2.0.
