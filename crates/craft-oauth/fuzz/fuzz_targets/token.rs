#![no_main]

use std::sync::OnceLock;
use std::time::Instant;

use craft_oauth::{DeviceEndpoints, Error, parse_token_response};
use libfuzzer_sys::fuzz_target;

static DEVICE_ENDPOINTS: OnceLock<DeviceEndpoints> = OnceLock::new();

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
    let endpoints = DEVICE_ENDPOINTS.get_or_init(|| {
        DeviceEndpoints::new("https://auth.example/device", "https://auth.example/token", "https://login.example", "fixture", &[]).unwrap()
    });
    let now = Instant::now();
    if let Ok(flow) = endpoints.accept_authorization(200, data, now) {
        let url = flow.verification_uri().strip_prefix("https://").unwrap();
        let authority = url.split(['/', '?']).next().unwrap();
        let (host, port) = authority.split_once(':').unwrap_or((authority, "443"));
        assert!(host.eq_ignore_ascii_case("login.example") && port.parse() == Ok(443_u16));
        assert!(printable(flow.user_code()) && flow.user_code().len() <= 128);
        assert!(flow.expires_at() > now);
    }
});
