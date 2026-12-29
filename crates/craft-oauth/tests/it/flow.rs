//! The authorization request, PKCE, the paste-back code and the provider data rules.

use craft_oauth::{AuthorizationFlow, Endpoints, Error, Field, code_challenge, parse_token_response};

use crate::support::{AUTHORIZE, CLIENT, ScriptedServer, TOKEN, endpoints, param, params};

const PASTE_PAGE: &str = "https://auth.example/oauth/code/callback";

#[test]
fn the_challenge_matches_the_rfc_7636_example() {
    // RFC 7636 Appendix B.
    assert_eq!(code_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
}

#[test]
fn each_flow_sends_its_own_state_and_s256_challenge() {
    let one = AuthorizationFlow::new(endpoints(), PASTE_PAGE).unwrap().authorization_url();
    let two = AuthorizationFlow::new(endpoints(), PASTE_PAGE).unwrap().authorization_url();
    assert_ne!(param(&one, "state"), param(&two, "state"), "two flows share a state");
    assert_ne!(param(&one, "code_challenge"), param(&two, "code_challenge"), "two flows share a verifier");
    let challenge = param(&one, "code_challenge").unwrap();
    assert!(
        challenge.len() == 43 && challenge.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
        "the challenge is not an unpadded base64url SHA-256"
    );
    let names: Vec<String> = params(&one).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["response_type", "client_id", "redirect_uri", "scope", "state", "code_challenge", "code_challenge_method", "prompt"]);
    assert_eq!(param(&one, "scope").as_deref(), Some("profile inference"));
}

#[test]
fn the_authorization_url_keeps_a_query_the_endpoint_already_has() {
    let endpoints = Endpoints::new("https://auth.example/authorize?tenant=a", TOKEN, CLIENT, &[], &[]).unwrap();
    let url = AuthorizationFlow::new(endpoints, PASTE_PAGE).unwrap().authorization_url();
    assert!(url.starts_with("https://auth.example/authorize?tenant=a&response_type=code&"), "{url}");
    assert_eq!(param(&url, "scope"), None, "an empty scope list still sends a scope");
    let endpoints = Endpoints::new("https://auth.example/authorize&", TOKEN, CLIENT, &[], &[]).unwrap();
    let url = AuthorizationFlow::new(endpoints, PASTE_PAGE).unwrap().authorization_url();
    assert!(url.starts_with("https://auth.example/authorize&?response_type=code&"), "{url}");
    let endpoints = Endpoints::new("https://auth.example/authorize?tenant=a?", TOKEN, CLIENT, &[], &[]).unwrap();
    let url = AuthorizationFlow::new(endpoints, PASTE_PAGE).unwrap().authorization_url();
    assert_eq!(param(&url, "tenant").as_deref(), Some("a?"), "{url}");
    assert_eq!(param(&url, "response_type").as_deref(), Some("code"), "{url}");
}

#[test]
fn a_pasted_code_may_hold_query_characters() {
    let flow = AuthorizationFlow::new(endpoints(), PASTE_PAGE).unwrap();
    let state = param(&flow.authorization_url(), "state").unwrap();
    // Codes that read as query strings too: the `state` after the last `#` ties them to the flow.
    let query_like = ["code=abc", "error=abc", "state=abc", "abc&code=def", "abc&error=def", "abc&state=def", "code=a&code=b", "code=a#b"];
    for code in ["abc?def", "abc&def", "abc=def", "a#b", "abc def"].into_iter().chain(query_like) {
        let pasted = flow.check_pasted(&format!("{code}#{state}"));
        assert_eq!(pasted.map(|code| code.expose_secret().to_owned()).ok().as_deref(), Some(code), "{code}");
    }
    // A query with a fragment and its own `state` is still read as a query.
    let pasted = flow.check_pasted(&format!("code=abc&state={state}#_=_"));
    assert_eq!(pasted.map(|code| code.expose_secret().to_owned()).ok().as_deref(), Some("abc"));
}

#[test]
fn a_pasted_code_may_read_as_a_url_without_a_query() {
    let flow = AuthorizationFlow::new(endpoints(), PASTE_PAGE).unwrap();
    let state = param(&flow.authorization_url(), "state").unwrap();
    for code in ["https://opaque", "HTTP://a/b", "https://a#b", "https://a#b?c", "https://a&code=b"] {
        let pasted = flow.check_pasted(&format!("{code}#{state}"));
        assert_eq!(pasted.map(|code| code.expose_secret().to_owned()).as_deref(), Ok(code));
    }
}

#[test]
fn a_loopback_redirect_uri_has_its_port_in_plain_decimal() {
    let refused = ["127.0.0.1:+8123", "127.0.0.1:08123", "[::1]:+8123", "[::1]:08123", "127.0.0.1:", "127.0.0.1:65536"];
    for authority in refused {
        let result = AuthorizationFlow::new(endpoints(), &format!("http://{authority}/callback")).map(|_| ());
        assert_eq!(result, Err(Error::Invalid(Field::RedirectUri)), "{authority}");
    }
}

#[test]
fn a_pasted_code_in_every_accepted_form_redeems_at_the_server() {
    let mut server = ScriptedServer::default();
    let forms: [fn(&crate::support::Issued) -> String; 5] = [
        |issued| issued.redirect_url(),
        |issued| issued.redirect_url().split_once('?').unwrap().1.to_owned(),
        |issued| format!("%63ode={}&%73tate={}", issued.code, issued.state),
        |issued| format!("  {}#{}\n", issued.code, issued.state),
        |issued| format!("{}#fragment", issued.redirect_url()),
    ];
    for (i, form) in forms.iter().enumerate() {
        let flow = AuthorizationFlow::new(endpoints(), PASTE_PAGE).unwrap();
        let issued = server.authorize(&flow.authorization_url());
        let code = flow.check_pasted(&form(&issued)).unwrap_or_else(|error| panic!("form {i}: {error}"));
        let request = flow.token_request(code);
        let (status, body) = server.redeem(&request);
        let tokens = parse_token_response(status, &body).unwrap_or_else(|error| panic!("form {i}: {error}"));
        assert_eq!(tokens.access().expose_secret(), format!("at-{}", issued.code));
        assert!(tokens.refresh().is_some() && tokens.expires_in().is_some());
    }
}

#[test]
fn a_code_redeems_only_with_its_own_flows_verifier() {
    let mut server = ScriptedServer::default();
    let first = AuthorizationFlow::new(endpoints(), PASTE_PAGE).unwrap();
    let second = AuthorizationFlow::new(endpoints(), PASTE_PAGE).unwrap();
    let issued = server.authorize(&first.authorization_url());
    let _ = server.authorize(&second.authorization_url());
    // A code captured from the first flow, redeemed with the second flow's verifier.
    let pasted = format!("{}#{}", issued.code, param(&second.authorization_url(), "state").unwrap());
    let code = second.check_pasted(&pasted).unwrap();
    let (status, body) = server.redeem(&second.token_request(code));
    assert!(matches!(parse_token_response(status, &body), Err(Error::Refused { status: 400, .. })));
}

#[test]
fn a_pasted_code_without_this_flows_state_is_refused() {
    let flow = AuthorizationFlow::new(endpoints(), PASTE_PAGE).unwrap();
    let state = param(&flow.authorization_url(), "state").unwrap();
    let other = param(&AuthorizationFlow::new(endpoints(), PASTE_PAGE).unwrap().authorization_url(), "state").unwrap();
    let cases = [
        ("abc123".to_owned(), Error::MissingState),
        ("code=abc123".to_owned(), Error::MissingState),
        ("code=abc123#".to_owned(), Error::MissingState),
        ("code=abc123#_=_".to_owned(), Error::MissingState),
        (format!("code=abc123#{other}"), Error::MissingState),
        (format!("abc123#{other}"), Error::StateMismatch),
        (format!("abc123#{}", &state[..42]), Error::StateMismatch),
        (format!("{PASTE_PAGE}?code=abc123&state={other}"), Error::StateMismatch),
        (format!("{PASTE_PAGE}?error=access_denied&state={other}"), Error::StateMismatch),
        (format!("{PASTE_PAGE}?state={state}"), Error::MissingCode),
        (format!("{PASTE_PAGE}#{other}"), Error::MissingState),
        (format!("{PASTE_PAGE}#?code=abc123&state={state}"), Error::MissingState),
        (format!("{PASTE_PAGE}?code=abc123#{state}"), Error::MissingState),
        (format!("{PASTE_PAGE}?code=abc123&state={other}#{state}"), Error::StateMismatch),
        (format!("https://opaque&state={state}#{other}"), Error::MissingState),
        (format!("{PASTE_PAGE}?code=a&code=b&state={state}"), Error::Malformed),
        (format!("{PASTE_PAGE}?code=a&state={state}&state={state}"), Error::Malformed),
        (format!("code=a&code=b&state={state}#{state}"), Error::Malformed),
        (format!("code=a&state={state}&state={state}#{state}"), Error::Malformed),
        (format!("%63ode=a&%73tate={other}"), Error::StateMismatch),
        (format!("%63ode=a&%73tate={state}&state={state}"), Error::Malformed),
        (format!("ab\u{7}c#{state}"), Error::Malformed),
        (format!("abc\tdef#{state}"), Error::Malformed),
        (format!("abc\u{7f}def#{state}"), Error::Malformed),
        (format!("abc\u{e9}def#{state}"), Error::Malformed),
        (format!("{PASTE_PAGE}?code=a%0Ab&state={state}"), Error::Malformed),
        (format!("{}#{state}", "c".repeat(8 * 1024)), Error::Malformed),
        ("   ".to_owned(), Error::MissingCode),
    ];
    for (input, expected) in cases {
        let shown: String = input.chars().take(60).collect();
        assert_eq!(flow.check_pasted(&input).err(), Some(expected), "{shown}");
    }
}

#[test]
fn a_pasted_provider_denial_preserves_its_error_code() {
    let flow = AuthorizationFlow::new(endpoints(), PASTE_PAGE).unwrap();
    let state = param(&flow.authorization_url(), "state").unwrap();
    for input in [format!("{PASTE_PAGE}?error=access_denied&state={state}"), format!("%65rror=access_denied&%73tate={state}")] {
        assert!(matches!(flow.check_pasted(&input), Err(Error::Denied(code)) if code.as_str() == "access_denied"));
    }
}

#[test]
fn provider_data_outside_the_rules_is_refused() {
    let invalid = |field| Err(Error::Invalid(field));
    let cases: [(&str, &str, &str, &[&str], &[(&str, &str)], Result<(), Error>); 21] = [
        ("https://auth.example/a?scope=x", TOKEN, CLIENT, &[], &[], invalid(Field::AuthorizeUrl)),
        ("https://auth.example/a?%73tat%65=x", TOKEN, CLIENT, &[], &[], invalid(Field::AuthorizeUrl)),
        ("https://auth.example/a?tenant=a", TOKEN, CLIENT, &[], &[("tenant", "b")], invalid(Field::ExtraParam)),
        ("http://auth.example/a", TOKEN, CLIENT, &[], &[], invalid(Field::AuthorizeUrl)),
        ("https://auth.example/a#f", TOKEN, CLIENT, &[], &[], invalid(Field::AuthorizeUrl)),
        ("https://user@auth.example/a", TOKEN, CLIENT, &[], &[], invalid(Field::AuthorizeUrl)),
        ("https:///a", TOKEN, CLIENT, &[], &[], invalid(Field::AuthorizeUrl)),
        (AUTHORIZE, "https://:443/token", CLIENT, &[], &[], invalid(Field::TokenUrl)),
        (AUTHORIZE, "https://[invalid]/token", CLIENT, &[], &[], invalid(Field::TokenUrl)),
        (AUTHORIZE, "https://auth.example:abc/token", CLIENT, &[], &[], invalid(Field::TokenUrl)),
        ("https://auth.example:8443/authorize", TOKEN, CLIENT, &[], &[], Ok(())),
        (AUTHORIZE, "https://auth.example/token?tenant=a", CLIENT, &[], &[], Ok(())),
        (AUTHORIZE, "https://auth.example/token?tenant=a&client_id=x", CLIENT, &[], &[], invalid(Field::TokenUrl)),
        (AUTHORIZE, "https://auth.example/token?code%5Fverifier=x", CLIENT, &[], &[], invalid(Field::TokenUrl)),
        (AUTHORIZE, "https://auth.example/t t", CLIENT, &[], &[], invalid(Field::TokenUrl)),
        (AUTHORIZE, TOKEN, "", &[], &[], invalid(Field::ClientId)),
        (AUTHORIZE, TOKEN, CLIENT, &["two words"], &[], invalid(Field::Scope)),
        (AUTHORIZE, TOKEN, CLIENT, &["quote\""], &[], invalid(Field::Scope)),
        (AUTHORIZE, TOKEN, CLIENT, &[], &[("state", "fixed")], invalid(Field::ExtraParam)),
        (AUTHORIZE, TOKEN, CLIENT, &[], &[("a", "1"), ("a", "2")], invalid(Field::ExtraParam)),
        (AUTHORIZE, TOKEN, CLIENT, &["a"], &[("code", "true")], Ok(())),
    ];
    for (authorize, token, client, scopes, extra, expected) in cases {
        assert_eq!(Endpoints::new(authorize, token, client, scopes, extra).map(|_| ()), expected, "{authorize} {token} {scopes:?} {extra:?}");
    }
    let authorities = [
        ("auth.example:1", true),
        ("auth.example:65535", true),
        ("auth-2.example", true),
        ("127.0.0.1:8443", true),
        ("[2001:db8::1]", true),
        ("[::1]:8443", true),
        ("1.auth-2.example", true),
        // A browser reads a host whose last label is a number as an IPv4 address.
        ("999.0.0.1", false),
        ("127.1", false),
        ("2130706433", false),
        ("127.0.0.0x1", false),
        ("auth.example.0X", false),
        ("auth..example", false),
        (".auth.example", false),
        ("auth.example.", false),
        ("-auth.example", false),
        ("auth-.example", false),
        ("auth_example", false),
        ("auth.example:", false),
        ("auth.example:0", false),
        ("auth.example:65536", false),
        ("auth.example:+443", false),
        ("auth.example:443:80", false),
        ("[::1", false),
        ("[::1]extra", false),
        ("[::1]:", false),
        ("::1", false),
    ];
    for (authority, usable) in authorities {
        let url = format!("https://{authority}/authorize");
        let expected = if usable { Ok(()) } else { invalid(Field::AuthorizeUrl) };
        assert_eq!(Endpoints::new(&url, TOKEN, CLIENT, &[], &[]).map(|_| ()), expected, "{url}");
    }
    let redirects = [
        ("http://127.0.0.1:8123/callback", true),
        ("http://[::1]:8123/callback", true),
        ("https://auth.example/code", true),
        ("https://auth.example:8443/code", true),
        ("https://[::1]:8443/code", true),
        ("https://:443/code", false),
        ("http://localhost:8123/callback", false),
        ("http://127.0.0.1/callback", false),
        ("http://127.0.0.1:0/callback", false),
        ("http://127.0.0.1.evil.example:80/", false),
        ("http://auth.example/code", false),
    ];
    for (uri, usable) in redirects {
        let result = AuthorizationFlow::new(endpoints(), uri).map(|_| ());
        assert_eq!(result.is_ok(), usable, "{uri}");
        if !usable {
            assert_eq!(result, invalid(Field::RedirectUri), "{uri}");
        }
    }
}
