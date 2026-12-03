//! Damaged redirects, pasted codes and token responses fail cleanly, and whatever is accepted keeps
//! the rules of RFC 6749.

use craft_oauth::{AuthorizationFlow, Error, parse_callback, parse_token_response};
use craft_testkit::hostile::{HammerConfig, hammer};

use crate::support::{endpoints, param};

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
