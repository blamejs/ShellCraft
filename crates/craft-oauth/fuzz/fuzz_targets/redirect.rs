#![no_main]

use std::sync::LazyLock;

use craft_oauth::{AuthorizationFlow, Endpoints, parse_callback};
use libfuzzer_sys::fuzz_target;

static FLOW: LazyLock<Option<(AuthorizationFlow, String)>> = LazyLock::new(|| {
    let endpoints = Endpoints::new("https://auth.example/authorize", "https://auth.example/token", "fuzz", &["a"], &[]).ok()?;
    let flow = AuthorizationFlow::new(endpoints, "http://127.0.0.1:5000/callback").ok()?;
    let url = flow.authorization_url();
    let (_, query) = url.split_once('?')?;
    let (_, state) = form_urlencoded::parse(query.as_bytes()).find(|(name, _)| name == "state")?;
    Some((flow, state.into_owned()))
});

fn printable(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| (0x20..0x7f).contains(&byte))
}

// A request head the loopback listener reads, and the same bytes as a pasted code. An accepted
// code or error has only the characters RFC 6749 allows.
fuzz_target!(|data: &[u8]| {
    if let Ok(Some(callback)) = parse_callback(data, "/callback")
        && let Some(code) = callback.error()
    {
        assert!(printable(code.as_str()));
    }
    let (Some((flow, state)), Ok(text)) = (FLOW.as_ref(), std::str::from_utf8(data)) else { return };
    let with_state = format!("{text}#{state}");
    for input in [text, with_state.as_str()] {
        if let Ok(code) = flow.check_pasted(input) {
            assert!(printable(code.expose_secret()));
        }
    }
});
