//! Reading the token endpoint's answer.

use std::time::Duration;

use craft_oauth::{AuthorizationFlow, Endpoints, Error, MAX_TOKEN_RESPONSE, parse_token_response};

use crate::support::{AUTHORIZE, CLIENT, TOKEN, param};

#[test]
fn a_token_response_accepts_the_scopes_requested_by_the_flow() {
    let first = "a".repeat(2048);
    let second = "b".repeat(2048);
    let endpoints = Endpoints::new(AUTHORIZE, TOKEN, CLIENT, &[&first, &second], &[]).unwrap();
    let flow = AuthorizationFlow::new(endpoints, "https://auth.example/oauth/paste").unwrap();
    let scope = param(&flow.authorization_url(), "scope").unwrap();
    assert_eq!(scope.len(), 4097);
    let answer = serde_json::json!({"access_token": "sample", "token_type": "Bearer", "scope": &scope});
    let tokens = parse_token_response(200, &serde_json::to_vec(&answer).unwrap()).unwrap();
    assert_eq!(tokens.scope(), Some(scope.as_str()));
}

#[test]
fn a_success_is_read_only_when_it_is_a_bearer_token_response() {
    let tokens = parse_token_response(
        200,
        br#"{"access_token":"a.b-c","token_type":"bearer","expires_in":28800,"refresh_token":"r","scope":"x y","extra":{"n":1}}"#,
    )
    .unwrap();
    assert_eq!(tokens.access().expose_secret(), "a.b-c");
    assert_eq!(tokens.refresh().map(|token| token.expose_secret()), Some("r"));
    assert_eq!(tokens.expires_in(), Some(Duration::from_secs(28800)));
    assert_eq!(tokens.scope(), Some("x y"));

    let refused: [&[u8]; 14] = [
        b"{\"access_token\":\"a\",\"token_type\":\"Bearer\",\"extra\":\"\xff\"}",
        br#"{"token_type":"Bearer"}"#,
        br#"{"access_token":"a"}"#,
        br#"{"access_token":"a","token_type":"mac"}"#,
        br#"{"access_token":"","token_type":"Bearer"}"#,
        br#"{"access_token":"a\nb","token_type":"Bearer"}"#,
        br#"{"access_token":"a","token_type":"Bearer","expires_in":-1}"#,
        br#"{"access_token":"a","token_type":"Bearer","expires_in":1.5}"#,
        br#"{"access_token":"a","token_type":"Bearer","refresh_token":7}"#,
        br#"{"access_token":"a","token_type":"Bearer","scope":"x  y"}"#,
        br#"{"access_token":"a","access_token":"b","token_type":"Bearer"}"#,
        br#"{"access_token":"a","token_type":"Bearer","error":"invalid_grant"}"#,
        br#"["access_token","a"]"#,
        br#"["a","Bearer",null,null,null,null]"#,
    ];
    for body in refused {
        assert!(matches!(parse_token_response(200, body), Err(Error::BadTokenResponse)), "{}", String::from_utf8_lossy(body));
    }
    let mut long = br#"{"access_token":"a","token_type":"Bearer","pad":""#.to_vec();
    long.resize(MAX_TOKEN_RESPONSE, b'x');
    long.extend_from_slice(br#""}"#);
    assert!(matches!(parse_token_response(200, &long), Err(Error::BadTokenResponse)));
}

#[test]
fn a_refusal_carries_the_oauth_error_code_when_it_has_one() {
    let refused = parse_token_response(400, br#"{"error":"invalid_grant","error_description":"expired"}"#);
    assert!(matches!(refused, Err(Error::Refused { status: 400, code }) if code.as_str() == "invalid_grant"));
    // Fields of a success that a refusal does not need are not checked in a refusal.
    for body in [br#"{"error":"invalid_grant","expires_in":-1}"#.as_slice(), br#"{"error":"invalid_grant","access_token":7,"scope":[]}"#] {
        let refused = parse_token_response(400, body);
        assert!(
            matches!(refused, Err(Error::Refused { status: 400, code }) if code.as_str() == "invalid_grant"),
            "{}",
            String::from_utf8_lossy(body)
        );
    }
    let cases: [(u16, &[u8]); 6] = [
        (500, b"<html>busy</html>"),
        (400, b"{\"error\":\"invalid_grant\",\"access_token\":\"\xff\"}"),
        (401, br#"{"error":"bad\"code"}"#),
        (400, br#"{"error":""}"#),
        (302, br#"{"access_token":"a","token_type":"Bearer"}"#),
        (400, br#"[null,null,null,null,null,"invalid_grant"]"#),
    ];
    for (status, body) in cases {
        assert_eq!(parse_token_response(status, body).err(), Some(Error::Status(status)), "{status}");
    }
}
