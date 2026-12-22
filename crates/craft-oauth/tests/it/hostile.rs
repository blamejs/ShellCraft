//! Damaged redirects, pasted codes and token responses fail cleanly, and whatever is accepted keeps
//! the rules of RFC 6749.

use craft_oauth::{AuthorizationFlow, Endpoints, Error, parse_callback, parse_token_response};
use craft_testkit::hostile::{HammerConfig, hammer};

use crate::support::{endpoints, param, params};

/// Provider data, one field per line: the authorization endpoint, the token endpoint, the client
/// id, the scopes separated by spaces, and the extra parameters as `name=value` joined by `&`.
const PROVIDERS: [&str; 3] = [
    "https://auth.example/authorize?tenant=a?\nhttps://auth.example/token\nc\na\n",
    "https://auth.example/oauth/authorize?tenant=a\nhttps://auth.example:8443/oauth/token\ntest-client\nprofile inference\nprompt=login&audience=api",
    "https://[2001:db8::1]/authorize\nhttps://127.0.0.1/token?x=1\nclient\n\n",
];

/// Parameters every authorization request carries once.
const SET_BY_THE_FLOW: [&str; 6] = ["response_type", "client_id", "redirect_uri", "state", "code_challenge", "code_challenge_method"];

const HEADS: [&str; 3] = [
    "GET /callback?code=abc_123-x.y~z&state=STATE HTTP/1.1\r\nHost: 127.0.0.1:5000\r\nAccept: */*\r\n\r\n",
    "GET /callback?error=access_denied&error_description=No%20thanks&state=STATE HTTP/1.0\r\n\r\n",
    "GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
];

const TOKENS: [&str; 2] = [
    r#"{"access_token":"at.1-2","token_type":"Bearer","expires_in":3600,"refresh_token":"rt_9","scope":"a b"}"#,
    r#"{"error":"invalid_grant","error_description":"The code has expired"}"#,
];

fn printable(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| (0x20..0x7f).contains(&byte))
}

#[test]
fn damaged_redirects_and_pasted_codes_fail_cleanly() {
    for (i, head) in HEADS.iter().enumerate() {
        let flow = AuthorizationFlow::new(endpoints(), "http://127.0.0.1:5000/callback").unwrap();
        let seed = head.replace("STATE", &param(&flow.authorization_url(), "state").unwrap());
        hammer(&HammerConfig::new(&format!("craft-oauth redirect head {i}"), 4_000), seed.as_bytes(), move |data| {
            if let Ok(Some(callback)) = parse_callback(data, "/callback")
                && let Some(code) = callback.error()
            {
                assert!(printable(code.as_str()) && !code.as_str().contains(['"', '\\']));
            }
            let Ok(text) = std::str::from_utf8(data) else { return };
            match flow.check_pasted(text) {
                Ok(code) => assert!(printable(code.expose_secret()), "an accepted code has characters RFC 6749 does not allow"),
                Err(Error::Denied(code)) => assert!(printable(code.as_str())),
                Err(_) => {}
            }
        });
    }
}

#[test]
fn damaged_codes_pasted_with_this_flows_state_fail_cleanly() {
    // Codes that read as query strings or URLs, each pasted with `#` and the flow's `state` after it.
    for (i, seed) in ["code=abc&error=x_y", "abc&state=def", "code=a&code=b&state=STATE", "https://opaque/a"].iter().enumerate() {
        let flow = AuthorizationFlow::new(endpoints(), "http://127.0.0.1:5000/callback").unwrap();
        let state = param(&flow.authorization_url(), "state").unwrap();
        let seed = seed.replace("STATE", &state);
        hammer(&HammerConfig::new(&format!("craft-oauth pasted code {i}"), 4_000), seed.as_bytes(), move |data| {
            let Ok(text) = std::str::from_utf8(data) else { return };
            match flow.check_pasted(&format!("{text}#{state}")) {
                Ok(code) => assert!(printable(code.expose_secret()), "an accepted code has characters RFC 6749 does not allow"),
                Err(Error::Denied(code)) => assert!(printable(code.as_str())),
                Err(_) => {}
            }
        });
    }
}

#[test]
fn damaged_token_responses_fail_cleanly() {
    for (i, seed) in TOKENS.iter().enumerate() {
        hammer(&HammerConfig::new(&format!("craft-oauth token response {i}"), 4_000), seed.as_bytes(), |data| {
            for status in [200, 400] {
                match parse_token_response(status, data) {
                    Ok(tokens) => {
                        assert_eq!(status, 200, "a refusal was read as tokens");
                        assert!(printable(tokens.access().expose_secret()));
                        assert!(tokens.refresh().is_none_or(|token| printable(token.expose_secret())));
                    }
                    Err(Error::Refused { code, .. }) => assert!(printable(code.as_str())),
                    Err(_) => {}
                }
            }
        });
    }
}

/// Splits a line at `separator`, with an empty line giving no items.
fn items(line: &str, separator: char) -> Vec<&str> {
    if line.is_empty() { Vec::new() } else { line.split(separator).collect() }
}

#[test]
fn damaged_provider_data_fails_cleanly() {
    for (i, seed) in PROVIDERS.iter().enumerate() {
        hammer(&HammerConfig::new(&format!("craft-oauth provider data {i}"), 4_000), seed.as_bytes(), |data| {
            let Ok(text) = std::str::from_utf8(data) else { return };
            let mut lines = text.split('\n');
            let mut next = || lines.next().unwrap_or_default();
            let (authorize, token, client, scopes) = (next(), next(), next(), items(next(), ' '));
            let extra: Vec<(&str, &str)> = items(next(), '&').into_iter().map(|pair| pair.split_once('=').unwrap_or((pair, ""))).collect();
            let Ok(endpoints) = Endpoints::new(authorize, token, client, &scopes, &extra) else { return };
            for url in [endpoints.authorize_url(), endpoints.token_url()] {
                assert!(url.starts_with("https://") && !url.contains('#') && printable(url), "an accepted endpoint is not a usable https URL");
            }
            let url = AuthorizationFlow::new(endpoints, "http://127.0.0.1:5000/callback").unwrap().authorization_url();
            assert!(printable(&url), "the authorization URL has characters a browser would rewrite");
            let mut names: Vec<String> = params(&url).into_iter().map(|(name, _)| name).collect();
            for name in SET_BY_THE_FLOW {
                assert!(names.iter().any(|sent| sent == name), "the authorization URL has no {name}");
            }
            names.sort_unstable();
            assert!(names.windows(2).all(|pair| pair[0] != pair[1]), "the authorization URL repeats a parameter");
        });
    }
}
