#![no_main]

use craft_keywrap::{Expected, PublicKey, SecretKey, Wrap, unwrap};
use libfuzzer_sys::fuzz_target;

// Both decoders, and an unwrap of whatever decodes as a wrap.
fuzz_target!(|bytes: &[u8]| {
    let _ = PublicKey::from_bytes(bytes);
    if let Ok(wrap) = Wrap::from_bytes(bytes) {
        let secret = SecretKey::from_seed(&[1; 32]);
        let h = *wrap.header();
        let expected = Expected { vault: h.vault, min_epoch: 0, recipient: h.recipient, subject: h.subject };
        let _ = unwrap(&secret, &wrap, &expected);
    }
});
