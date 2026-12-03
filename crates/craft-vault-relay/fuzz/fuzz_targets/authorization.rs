#![no_main]

use craft_vault_relay::Authorization;
use libfuzzer_sys::fuzz_target;

// A header value that parses prints back as the same bytes.
fuzz_target!(|value: &[u8]| {
    let Ok(value) = std::str::from_utf8(value) else { return };
    if let Ok(auth) = Authorization::parse(value) {
        assert_eq!(auth.header_value(), value);
    }
});
