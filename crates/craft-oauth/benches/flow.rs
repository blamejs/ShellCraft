//! Time per operation of a sign-in's steps, printed as nanoseconds.
//!
//! Run with `cargo bench -p craft-oauth`. The provider data has two scopes and one extra
//! parameter, and the code is 64 characters long.

use std::hint::black_box;
use std::time::Instant;

use craft_oauth::{AuthorizationFlow, Endpoints, parse_callback, parse_token_response};

const ROUNDS: u32 = 100_000;
const REDIRECT: &str = "http://127.0.0.1:49152/callback";

fn report(name: &str, start: Instant) {
    let nanos = start.elapsed().as_nanos() / u128::from(ROUNDS);
    println!("{name:<40} {nanos:>6} ns");
}

fn main() {
    let Ok(endpoints) = Endpoints::new(
        "https://auth.example/oauth/authorize",
        "https://auth.example/oauth/token",
        "bench-client",
        &["profile", "inference"],
        &[("prompt", "login")],
    ) else {
        return;
    };
    let Ok(flow) = AuthorizationFlow::new(endpoints.clone(), REDIRECT) else { return };
    let url = flow.authorization_url();
    let state = url.split("state=").nth(1).and_then(|rest| rest.split('&').next()).unwrap_or_default();
    let code = "c".repeat(64);
    let pasted = format!("{code}#{state}");
    let head = format!("GET /callback?code={code}&state={state} HTTP/1.1\r\nHost: 127.0.0.1:49152\r\nAccept: */*\r\n\r\n");
    let response = br#"{"access_token":"at.0123456789abcdef","token_type":"Bearer","expires_in":28800,"refresh_token":"rt.0123456789abcdef","scope":"profile inference"}"#;

    let start = Instant::now();
    for _ in 0..ROUNDS {
        black_box(AuthorizationFlow::new(black_box(endpoints.clone()), REDIRECT).is_ok());
    }
    report("new flow (verifier, state)", start);

    let start = Instant::now();
    for _ in 0..ROUNDS {
        black_box(black_box(&flow).authorization_url());
    }
    report("authorization_url", start);

    let start = Instant::now();
    for _ in 0..ROUNDS {
        black_box(black_box(&flow).check_pasted(black_box(&pasted)).is_ok());
    }
    report("check_pasted, code#state", start);

    let start = Instant::now();
    for _ in 0..ROUNDS {
        black_box(parse_callback(black_box(head.as_bytes()), "/callback").is_ok());
    }
    report("parse_callback, request head", start);

    let start = Instant::now();
    for _ in 0..ROUNDS {
        let Ok(flow) = AuthorizationFlow::new(endpoints.clone(), REDIRECT) else { return };
        let Ok(code) = flow.check_pasted(&format!("{code}#{}", state_of(&flow))) else { return };
        black_box(flow.token_request(code));
    }
    report("new flow, url, paste, token_request", start);

    let start = Instant::now();
    for _ in 0..ROUNDS {
        black_box(parse_token_response(200, black_box(response)).is_ok());
    }
    report("parse_token_response", start);
}

fn state_of(flow: &AuthorizationFlow) -> String {
    let url = flow.authorization_url();
    url.split("state=").nth(1).and_then(|rest| rest.split('&').next()).unwrap_or_default().to_owned()
}
