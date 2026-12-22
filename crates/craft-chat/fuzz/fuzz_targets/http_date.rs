#![no_main]

use craft_chat::ServerTime;
use craft_chat::time::MAX_HTTP_DATE;
use libfuzzer_sys::fuzz_target;

// Any header value reads without failing, and a date that is accepted reads the same with a
// comment after it.
fuzz_target!(|text: &str| {
    let Some(at) = ServerTime::from_http_date(text) else { return };
    let commented = format!("{}(x)", text.trim_ascii());
    if commented.len() <= MAX_HTTP_DATE {
        assert_eq!(ServerTime::from_http_date(&commented), Some(at));
    }
});
