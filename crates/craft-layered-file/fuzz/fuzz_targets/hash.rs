#![no_main]

use craft_layered_file::ContentHash;
use libfuzzer_sys::fuzz_target;

// The first 32 bytes, written as hexadecimal digits in either letter case, parse back as those
// bytes. Any text that parses as a content hash writes back as the same hash in lowercase digits.
fuzz_target!(|data: &[u8]| {
    if let Some((bytes, rest)) = data.split_first_chunk::<32>() {
        let lower = ContentHash::from_bytes(*bytes).to_string();
        let digits = if rest.first().is_some_and(|b| b & 1 == 1) { lower.to_ascii_uppercase() } else { lower };
        assert_eq!(ContentHash::parse_hex(&digits).ok().map(|h| *h.as_bytes()), Some(*bytes));
    }
    let Ok(text) = std::str::from_utf8(data) else { return };
    let Ok(hash) = ContentHash::parse_hex(text) else { return };
    let written = hash.to_string();
    assert_eq!(written, text.to_ascii_lowercase());
    assert_eq!(ContentHash::parse_hex(&written).ok(), Some(hash));
});
