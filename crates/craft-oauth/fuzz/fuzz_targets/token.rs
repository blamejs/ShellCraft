#![no_main]

use craft_oauth::{Error, parse_token_response};
use libfuzzer_sys::fuzz_target;

fn printable(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| (0x20..0x7f).contains(&byte))
}

// A token endpoint's answer, read as a success and as a refusal. Accepted tokens and error codes
// have only the characters RFC 6749 allows, and a refusal is never read as tokens.
fuzz_target!(|data: &[u8]| {
    if let Ok(tokens) = parse_token_response(200, data) {
        assert!(printable(tokens.access().expose_secret()));
        assert!(tokens.refresh().is_none_or(|token| printable(token.expose_secret())));
    }
    match parse_token_response(400, data) {
        Ok(_) => panic!("a refusal was read as tokens"),
        Err(Error::Refused { code, .. }) => assert!(printable(code.as_str())),
        Err(_) => {}
    }
});
