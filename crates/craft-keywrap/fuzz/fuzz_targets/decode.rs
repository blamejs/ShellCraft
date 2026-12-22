#![no_main]

use std::sync::LazyLock;

use craft_keywrap::{Expected, PublicKey, SecretKey, Wrap, unwrap};
use libfuzzer_sys::fuzz_target;

static SECRET: LazyLock<SecretKey> = LazyLock::new(|| SecretKey::from_seed(&[1; 32]));

/// The place of the key fingerprint in a wrap's header: after the version, vault, epoch and
/// recipient.
const FINGERPRINT: std::ops::Range<usize> = 42..74;

fn try_unwrap(wrap: &Wrap) {
    let h = *wrap.header();
    let expected = Expected { vault: h.vault, min_epoch: 0, recipient: h.recipient, subject: h.subject };
    let _ = unwrap(&SECRET, wrap, &expected);
}

// Both decoders, and an unwrap of whatever decodes as a wrap: as it is, and with the fingerprint of
// the key that opens it, so that a malformed encapsulation or ciphertext gets past the key check.
fuzz_target!(|bytes: &[u8]| {
    let _ = PublicKey::from_bytes(bytes);
    if let Ok(wrap) = Wrap::from_bytes(bytes) {
        try_unwrap(&wrap);
        let mut addressed = wrap.to_bytes();
        addressed[FINGERPRINT].copy_from_slice(&SECRET.public_key().fingerprint().0);
        if let Ok(wrap) = Wrap::from_bytes(&addressed) {
            assert_eq!(wrap.header().fingerprint, SECRET.public_key().fingerprint());
            try_unwrap(&wrap);
        }
    }
});
