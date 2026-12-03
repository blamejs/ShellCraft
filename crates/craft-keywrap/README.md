# craft-keywrap

Wraps a 32-byte key to one device with single-shot HPKE (RFC 9180) in Base mode: X-Wing
(ML-KEM-768 with X25519, KEM id `0x647a`) as the KEM, HKDF-SHA256 as the KDF and ChaCha20-Poly1305
as the AEAD. `craft-vault` uses it to wrap item keys to devices and to the recovery key. The crate
does no I/O, reads no clock and takes its randomness from the caller, and it compiles for
`wasm32-unknown-unknown`.

## Keys

`SecretKey::from_seed` derives a device's key pair from a 32-byte seed with X-Wing's key
derivation; the caller keeps the seed in its key store. `SecretKey::generate` draws the seed from
the caller's `CryptoRng`. The seed and the private key are zeroed when the key pair is dropped, and
its `Debug` form shows only the public key's fingerprint.

A `PublicKey` is 1,216 bytes. `PublicKey::from_bytes` refuses another length and a key whose
ML-KEM part is not a valid key. Its `Fingerprint` is a 32-byte BLAKE3 hash of the key.

## Wraps

`wrap` seals a key to a public key under a 106-byte `Header`: the wrap version (1), the vault id,
the vault's epoch, the recipient id, the recipient key's fingerprint and a 32-byte subject that the
caller chooses to name what the key is for. The header is the HPKE associated data, so a wrap whose
header was changed does not open. A `Wrap` is 1,274 bytes: the header, the 1,120-byte encapsulated
key, and the sealed key with its 16-byte tag. Every wrap draws a fresh encapsulation, so two wraps
of the same key to the same device have different encapsulated keys and sealed keys.

`unwrap` checks the header against the `Expected` vault, recipient and subject, refuses a wrap
from an epoch before `min_epoch`, and refuses a wrap made to another public key, all before it
opens anything. The unwrapped key is zeroed when dropped.

`Wrap::from_bytes` reads one wrap and refuses a short record, trailing bytes and a wrap version
other than 1.

## Dependencies

The HPKE suite comes from `hpke` 0.15.1, with `x-wing` 0.1.1, `ml-kem` 0.3.4, `x25519-dalek`
3.0.0, `hkdf` 0.13.0 and `chacha20poly1305` 0.11.0 pinned to exact versions in `Cargo.toml`. An
update to any of them that changes the bytes of a wrap needs a new wrap version.

## Tests

`cargo test -p craft-keywrap` runs the X-Wing, HKDF-SHA256, ChaCha20-Poly1305 Base-mode test
vector from the test vectors of draft-ietf-hpke-pq (key derivation from `ikmR` and the first
encryption), the wrap and unwrap tests, and the hostile-input sweep of the wrap and public key
decoders. The fuzz target in `fuzz/` decodes public keys and wraps and unwraps what decodes:

```sh
cd fuzz && cargo +nightly fuzz run decode
```

## License

MIT OR Apache-2.0.
