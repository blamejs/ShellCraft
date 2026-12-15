//! Damaged redirects, pasted codes, provider URLs, token responses and proxy answers fail cleanly,
//! and whatever is accepted keeps the rules of RFC 6749 and RFC 9110.

use craft_oauth::{AuthorizationFlow, Endpoints, Error, MAX_PROXY_HEAD, Proxy, parse_callback, parse_connect_reply, parse_token_response};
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

const URLS: [&str; 4] = [
    "https://auth.example:443/oauth/authorize?tenant=a%20b&audience=api",
    "https://[2001:db8::1]:65535/token",
    "https://10.0.0.1:1/a?%73tat%65=x",
    "https://Sub-1.auth.example/a/b?c=d&e",
];

const PROXY_ANSWERS: [&str; 2] = [
    "HTTP/1.1 200 Connection established\r\n\r\n",
    "HTTP/1.0 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"proxy\"\r\nContent-Length: 0\r\n\r\n",
];

fn printable(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| (0x20..0x7f).contains(&byte))
}

#[test]
fn damaged_redirects_and_pasted_codes_fail_cleanly() {
    for (i, input) in HEADS.into_iter().chain(["code=abc"]).enumerate() {
        let flow = AuthorizationFlow::new(endpoints(), "http://127.0.0.1:5000/callback").unwrap();
        let state = param(&flow.authorization_url(), "state").unwrap();
        let seed = input.replace("STATE", &state);
        hammer(&HammerConfig::new(&format!("craft-oauth redirect head {i}"), 4_000), seed.as_bytes(), move |data| {
            if let Ok(Some(callback)) = parse_callback(data, "/callback")
                && let Some(code) = callback.error()
            {
                assert!(printable(code.as_str()) && !code.as_str().contains(['"', '\\']));
            }
            let Ok(text) = std::str::from_utf8(data) else { return };
            let with_state = format!("{text}#{state}");
            for input in [text, with_state.as_str()] {
                match flow.check_pasted(input) {
                    Ok(code) => assert!(printable(code.expose_secret()), "an accepted code has characters RFC 6749 does not allow"),
                    Err(Error::Denied(code)) => assert!(printable(code.as_str())),
                    Err(_) => {}
                }
            }
        });
    }
}

/// The port of an accepted authority, read independently of the crate: digits after the host,
/// from 1 to 65535. `None` when the authority has no port.
fn accepted_port(authority: &str) -> Option<u16> {
    let port = match authority.strip_prefix('[') {
        Some(rest) => {
            let (host, suffix) = rest.split_once(']').expect("an accepted IPv6 host has its closing bracket");
            assert!(host.parse::<std::net::Ipv6Addr>().is_ok(), "{authority}");
            suffix.strip_prefix(':')
        }
        None => {
            let (host, port) = authority.split_once(':').map_or((authority, None), |(host, port)| (host, Some(port)));
            assert!(!host.is_empty() && host.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.'), "{authority}");
            port
        }
    }?;
    assert!(!port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()), "{authority}");
    let port: u16 = port.parse().unwrap_or_else(|_| panic!("an accepted port is not below 65536: {authority}"));
    assert_ne!(port, 0, "{authority}");
    Some(port)
}

#[test]
fn damaged_provider_urls_fail_cleanly() {
    const RESERVED: [&str; 7] = ["response_type", "client_id", "redirect_uri", "scope", "state", "code_challenge", "code_challenge_method"];
    for (i, seed) in URLS.iter().enumerate() {
        hammer(&HammerConfig::new(&format!("craft-oauth provider url {i}"), 4_000), seed.as_bytes(), |data| {
            let Ok(url) = std::str::from_utf8(data) else { return };
            let accepted = |url: &str| {
                assert!(url.len() <= 2048 && url.bytes().all(|byte| byte > 0x20 && byte < 0x7f) && !url.contains('#'), "{url:?}");
                let rest = url.strip_prefix("https://").unwrap_or_else(|| panic!("an accepted URL is not https: {url:?}"));
                let _ = accepted_port(rest.split(['/', '?']).next().unwrap_or_default());
            };
            if let Ok(endpoints) = Endpoints::new(url, "https://auth.example/token", "client", &[], &[]) {
                accepted(endpoints.authorize_url());
                let query = url.split_once('?').map_or("", |(_, query)| query);
                let mut names: Vec<String> = form_urlencoded::parse(query.as_bytes()).map(|(name, _)| name.into_owned()).collect();
                assert!(names.iter().all(|name| !RESERVED.contains(&name.as_str())), "{url:?}");
                names.sort_unstable();
                assert!(names.windows(2).all(|pair| pair[0] != pair[1]), "a parameter appears twice: {url:?}");
            }
            if let Ok(endpoints) = Endpoints::new("https://auth.example/authorize", url, "client", &[], &[]) {
                accepted(endpoints.token_url());
            }
            if Proxy::new(url, 8080).is_ok() && url.parse::<std::net::IpAddr>().is_err() {
                assert!(url.strip_prefix('[').is_none_or(|rest| rest.ends_with(']')), "{url:?}");
                assert_eq!(accepted_port(url), None, "a proxy host carries a port: {url:?}");
            }
        });
    }
}

#[test]
fn damaged_proxy_answers_fail_cleanly() {
    for (i, seed) in PROXY_ANSWERS.iter().enumerate() {
        hammer(&HammerConfig::new(&format!("craft-oauth proxy answer {i}"), 4_000), seed.as_bytes(), |data| match parse_connect_reply(data) {
            Ok(Some(length)) => {
                assert!(length <= data.len() && length <= MAX_PROXY_HEAD, "the head runs past what was read");
                assert!(data[..length].ends_with(b"\r\n\r\n"), "the head does not end with an empty line");
            }
            Ok(None) => assert!(data.len() < MAX_PROXY_HEAD, "an unfinished head past the limit was accepted"),
            Err(Error::ProxyRefused(status)) => assert!((100..600).contains(&status) && !(200..300).contains(&status), "{status}"),
            Err(error) => assert_eq!(error, Error::ProxyHttp),
        });
    }
}

#[test]
fn a_proxy_answer_with_bytes_outside_printable_ascii_or_a_line_without_a_colon_is_refused() {
    let refused: [&[u8]; 10] = [
        b"HTTP/1.1 200 OK\r\nX-Note: a\x01b\r\n\r\n",
        b"HTTP/1.1 200 OK\x7f\r\n\r\n",
        "HTTP/1.1 200 OK\r\nX-Note: caf\u{e9}\r\n\r\n".as_bytes(),
        b"HTTP/1.1 407 Proxy Authentication Required\r\nX-Note: \x00\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nno colon here\r\n\r\n",
        b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate\r\n\r\n",
        b"HTTP/1.1 200 OK\r\n: x\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nX-Note : x\r\n\r\n",
        b"HTTP/1.1 200 OK\r\n X-Note: x\r\n\r\n",
        b"HTTP/1.1 100 Continue\r\n: x\r\n\r\nHTTP/1.1 200 OK\r\n\r\n",
    ];
    for answer in refused {
        assert_eq!(parse_connect_reply(answer), Err(Error::ProxyHttp), "{:?}", String::from_utf8_lossy(answer));
    }
    let accepted = b"HTTP/1.1 200 OK\r\nX-Note: a\tb\r\nVia: 1.1 proxy\r\n\r\n";
    assert_eq!(parse_connect_reply(accepted), Ok(Some(accepted.len())));
    let folded = b"HTTP/1.1 103 Early Hints\r\nLink: </a>;\r\n rel=preload\r\n\r\n\
                   HTTP/1.1 200 OK\r\nX-Note: a\r\n\tb\r\n\r\n";
    assert_eq!(parse_connect_reply(folded), Ok(Some(folded.len())));
}

#[test]
fn interim_1xx_heads_before_the_proxy_answer_are_skipped() {
    let interim = "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\n";
    let accepted = format!("{interim}HTTP/1.1 200 Connection established\r\n\r\n");
    assert_eq!(parse_connect_reply(accepted.as_bytes()), Ok(Some(accepted.len())));
    assert_eq!(parse_connect_reply(format!("{interim}HTTP/1.1 200 OK\r\n").as_bytes()), Ok(None));
    assert_eq!(parse_connect_reply(interim.as_bytes()), Ok(None));
    let refused = format!("{interim}HTTP/1.1 407 Proxy Authentication Required\r\n\r\n");
    assert_eq!(parse_connect_reply(refused.as_bytes()), Err(Error::ProxyRefused(407)));
    assert_eq!(parse_connect_reply(b"HTTP/1.1 101 Switching Protocols\r\n\r\n"), Err(Error::ProxyRefused(101)));
    assert_eq!(parse_connect_reply(b"HTTP/1.1 100 Continue\r\n\x01\r\n\r\n"), Err(Error::ProxyHttp));
    // The limit covers the interim heads and the final head together.
    let mut long = "HTTP/1.1 100 Continue\r\n\r\n".repeat(MAX_PROXY_HEAD / 25 + 1);
    long.push_str("HTTP/1.1 200 OK\r\n\r\n");
    assert_eq!(parse_connect_reply(long.as_bytes()), Err(Error::ProxyHttp));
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
