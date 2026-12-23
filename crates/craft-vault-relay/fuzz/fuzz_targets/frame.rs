#![no_main]

use craft_vault_relay::frame;
use libfuzzer_sys::fuzz_target;

// A list of records that splits joins back to the same bytes, within the record bound.
fuzz_target!(|body: &[u8]| {
    if let Ok(records) = frame::split(body, 32) {
        assert!(records.len() <= 32);
        assert_eq!(frame::join(records.iter().copied()), body);
    }
});
