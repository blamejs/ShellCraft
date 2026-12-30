//! Damaged redirects, redirect URIs, pasted codes, token responses, provider URLs, allowlist
//! entries, proxy hosts and proxy answers fail cleanly, and whatever is accepted keeps the rules of
//! RFC 6749 and RFC 9110 and the checks the crate documents.

use std::net::{IpAddr, Ipv6Addr};
use std::time::Instant;

use craft_oauth::{
    AuthorizationFlow, DeviceEndpoints, Endpoints, Error, Field, LoopbackListener, MAX_PROXY_HEAD, Proxy, TokenClient, parse_callback,
    parse_connect_reply, parse_token_response,
};
use craft_testkit::hostile::{HammerConfig, hammer};

use crate::support::{AUTHORIZE, CLIENT, TOKEN, endpoints, param, params, target};

/// Provider data, one field per line: the authorization endpoint, the token endpoint, the client
/// id, the scopes separated by spaces, the extra parameters as `name=value` joined by `&`, and the
/// redirect URI.
const PROVIDERS: [&str; 3] = [
    "https://auth.example/authorize?tenant=a?\nhttps://auth.example/token\nc\na\n\nhttp://127.0.0.1:5000/callback",
    "https://auth.example/oauth/authorize?tenant=a\nhttps://auth.example:8443/oauth/token\ntest-client\nprofile inference\nprompt=login&audience=api\nhttps://auth.example/code?x=%2F",
    "https://[2001:db8::1]/authorize\nhttps://127.0.0.1/token?x=1\nclient\n\n\nhttp://[::1]:49152/cb",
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

const PROXY_ANSWERS: [&str; 2] = [
    "HTTP/1.1 200 Connection established\r\n\r\n",
    "HTTP/1.0 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"proxy\"\r\nContent-Length: 0\r\n\r\n",
];

#[test]
fn mutated_listener_paths_are_refused_or_preserved_in_the_redirect() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_io().build().unwrap();
    hammer(&HammerConfig::new("craft-oauth listener path", 4_000), b"/login/~desktop/callback.v1", move |data| {
        let Ok(path) = std::str::from_utf8(data) else { return };
        match runtime.block_on(LoopbackListener::bind(path)) {
            Err(Error::Invalid(Field::Path)) => {}
            accepted => {
                let listener = accepted.expect("a path either binds or is rejected before opening the socket");
                assert_eq!(target(listener.redirect_uri()), path);
                assert!(path.len() <= 256 && path.starts_with('/'));
                assert!(path.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte)));
                assert!(!path.contains("//") && !path.split('/').any(|part| matches!(part, "." | "..")));
                assert!(path == "/" || !path.ends_with('/'));
            }
        }
    });
}

fn printable(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| (0x20..0x7f).contains(&byte))
}

#[test]
fn damaged_device_responses_fail_cleanly() {
    let endpoints = DeviceEndpoints::new(AUTHORIZE, TOKEN, "https://login.example", CLIENT, &[]).unwrap();
    let seed = br#"{"device_code":"d-\u0031","user_code":"ABCD","verification_uri":"https://login.example/verify","expires_in":90}"#;
    let now = Instant::now();
    hammer(&HammerConfig::new("craft-oauth device response", 4_000), seed, move |data| {
        if let Ok(flow) = endpoints.accept_authorization(200, data, now) {
            let url = flow.verification_uri().strip_prefix("https://").unwrap();
            let authority = url.split(['/', '?']).next().unwrap();
            let (host, port) = authority.split_once(':').unwrap_or((authority, "443"));
            assert!(host.eq_ignore_ascii_case("login.example") && port.parse() == Ok(443_u16));
            assert!(printable(flow.user_code()) && flow.user_code().len() <= 128);
            assert!(flow.expires_at() > now);
        }
    });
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
fn damaged_proxy_hosts_fail_cleanly() {
    for (i, seed) in ["Proxy-1.example", "[2001:db8::1]", "2001:db8::1", "10.0.0.1"].iter().enumerate() {
        hammer(&HammerConfig::new(&format!("craft-oauth proxy host {i}"), 4_000), seed.as_bytes(), |data| {
            let Ok(host) = std::str::from_utf8(data) else { return };
            match Proxy::new(host, 8080) {
                Ok(_) => {
                    let usable = match host.strip_prefix('[') {
                        Some(rest) => rest.strip_suffix(']').is_some_and(|ip| ip.parse::<Ipv6Addr>().is_ok()),
                        None if host.parse::<IpAddr>().is_ok() => true,
                        None => !host.is_empty() && host.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.'),
                    };
                    assert!(usable, "{host:?} was accepted as a proxy host");
                }
                Err(Error::Invalid(Field::Proxy)) => {}
                Err(other) => panic!("a proxy host failed with {other:?}"),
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
fn a_proxy_answer_with_control_bytes_or_a_line_without_a_colon_is_refused() {
    let refused: [&[u8]; 11] = [
        b"HTTP/1.1 200 OK\r\nX-Note: a\x01b\r\n\r\n",
        b"HTTP/1.1 200 OK\x7f\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nX-Not\xe9: x\r\n\r\n",
        b"HTTP/1.1 200\xe9OK\r\n\r\n",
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
    // A reason phrase and a header value may hold bytes above ASCII, in any encoding (RFC 9110
    // section 5.5 and RFC 9112 section 4).
    let opaque = b"HTTP/1.1 200 Connexion \xe9tablie\r\nX-Note: caf\xc3\xa9 \xff\r\n\r\n";
    assert_eq!(parse_connect_reply(opaque), Ok(Some(opaque.len())));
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

/// Whether a URL has only characters RFC 3986 allows, without a fragment, and has two hex digits
/// after each `%`.
fn is_uri_text(url: &str) -> bool {
    url.bytes().all(|byte| byte.is_ascii_graphic() && !br##"#"<>\^`{|}"##.contains(&byte))
        && url.split('%').skip(1).all(|rest| rest.len() >= 2 && rest.bytes().take(2).all(|byte| byte.is_ascii_hexdigit()))
}

/// The authority of an `https` or `http` URL: the text after the scheme up to the path or query.
fn authority(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    rest.split(['/', '?']).next()
}

/// The host and port of an authority, read independently of the crate: a bracketed IPv6 address
/// or the text before the first `:`.
fn host_and_port(authority: &str) -> (&str, Option<&str>) {
    if let Some((host, suffix)) = authority.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
        (host, suffix.strip_prefix(':'))
    } else {
        authority.split_once(':').map_or((authority, None), |(host, port)| (host, Some(port)))
    }
}

/// What an accepted provider or redirect URL keeps: the characters of RFC 3986, no fragment, no user
/// information, at most 2048 bytes, and a nonzero decimal port when it has one.
fn assert_usable_url(url: &str) {
    assert!(url.len() <= 2048 && is_uri_text(url), "an accepted URL is not a URI: {url:?}");
    let authority = authority(url).unwrap_or_else(|| panic!("an accepted URL has no authority: {url:?}"));
    assert!(!authority.is_empty() && !authority.contains(['@', '%']), "an accepted URL has the authority {authority:?}");
    if let (_, Some(port)) = host_and_port(authority) {
        let decimal = !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit());
        assert!(decimal && port.parse::<u16>().is_ok_and(|port| port != 0), "an accepted URL has port {port:?}");
    }
}

/// Checks a redirect URI the flow accepted, without the crate's own parser: a usable `https` URL, or
/// `http` on a loopback address with its port in plain decimal.
fn assert_usable_redirect(uri: &str) {
    assert_usable_url(uri);
    if !uri.starts_with("https://") {
        let port = uri.strip_prefix("http://127.0.0.1:").or_else(|| uri.strip_prefix("http://[::1]:")).expect("http only on a loopback address");
        let port = port.split(['/', '?']).next().unwrap();
        assert!(port.parse::<u16>().is_ok_and(|number| number != 0 && number.to_string() == port), "an accepted redirect URI has the port {port:?}");
    }
}

#[test]
fn damaged_provider_urls_fail_cleanly() {
    for (i, seed) in [AUTHORIZE, TOKEN, "https://[2001:db8::1]:8443/oauth/token?tenant=t", "https://192.0.2.7:443/a?b=c"].iter().enumerate() {
        hammer(&HammerConfig::new(&format!("craft-oauth provider URL {i}"), 4_000), seed.as_bytes(), |data| {
            let Ok(url) = std::str::from_utf8(data) else { return };
            match Endpoints::new(url, TOKEN, CLIENT, &["profile"], &[]) {
                Ok(endpoints) => {
                    assert_eq!(endpoints.authorize_url(), url);
                    assert!(url.starts_with("https://"));
                    assert_usable_url(url);
                }
                // A parameter repeated in the endpoint's own query is refused as an extra parameter.
                Err(Error::Invalid(Field::AuthorizeUrl | Field::ExtraParam)) => {}
                Err(other) => panic!("an authorization URL failed with {other:?}"),
            }
            match Endpoints::new(AUTHORIZE, url, CLIENT, &["profile"], &[]) {
                Ok(endpoints) => {
                    assert_eq!(endpoints.token_url(), url);
                    assert!(url.starts_with("https://"));
                    assert_usable_url(url);
                }
                Err(Error::Invalid(Field::TokenUrl)) => {}
                Err(other) => panic!("a token URL failed with {other:?}"),
            }
        });
    }
}

#[test]
fn provider_url_ports_and_authorities_at_the_edges() {
    let token = |url: &str| Endpoints::new(AUTHORIZE, url, CLIENT, &[], &[]).map(|_| ());
    assert_eq!(token("https://auth.example:65535/token"), Ok(()));
    assert_eq!(token("https://[::1]:1/token"), Ok(()));
    for refused in [
        "https://auth.example:65536/token",
        "https://auth.example:0/token",
        "https://auth.example:/token",
        "https://auth.example:+443/token",
        "https://user@auth.example/token",
        "https://auth.example/token#f",
        "https://[::1/token",
        "https://[::1]x/token",
        "https://-auth.example/token",
        "https://auth..example/token",
        "http://auth.example/token",
    ] {
        assert_eq!(token(refused), Err(Error::Invalid(Field::TokenUrl)), "{refused}");
    }
}

#[test]
fn damaged_redirect_uris_fail_cleanly() {
    let seeds = ["http://127.0.0.1:5000/callback?x=%2F", "http://[::1]:49152/cb", "https://app.example:8443/a%20b?x=1", "https://[2001:db8::1]/cb"];
    for (i, seed) in seeds.iter().enumerate() {
        hammer(&HammerConfig::new(&format!("craft-oauth redirect URI {i}"), 4_000), seed.as_bytes(), |data| {
            let Ok(uri) = std::str::from_utf8(data) else { return };
            match AuthorizationFlow::new(endpoints(), uri) {
                Ok(flow) => {
                    assert_usable_redirect(uri);
                    assert_eq!(flow.redirect_uri(), uri);
                }
                Err(error) => assert_eq!(error, Error::Invalid(Field::RedirectUri)),
            }
        });
    }
}

#[test]
fn redirect_uri_ports_at_the_edges() {
    let flow = |uri: &str| AuthorizationFlow::new(endpoints(), uri).map(|_| ());
    assert_eq!(flow("http://127.0.0.1:65535/callback"), Ok(()));
    assert_eq!(flow("http://[::1]:1/callback"), Ok(()));
    for refused in [
        "http://127.0.0.1:65536/callback",
        "http://127.0.0.1:0/callback",
        "http://127.0.0.1:/callback",
        "http://127.0.0.1:+5000/callback",
        "http://[::1]:+5000/callback",
        "http://127.0.0.1/callback",
        "http://localhost:5000/callback",
        "http://127.0.0.1:5000/callback#f",
    ] {
        assert_eq!(flow(refused), Err(Error::Invalid(Field::RedirectUri)), "{refused}");
    }
}

/// The allowlist the token URL sweep uses, and whether `host`, as a URL writes it, is on it.
const ALLOWED: [&str; 3] = ["auth.example", "::1", "192.0.2.7"];

fn on_allowlist(host: &str) -> bool {
    host.eq_ignore_ascii_case("auth.example")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip == IpAddr::from(Ipv6Addr::LOCALHOST) || ip == IpAddr::from([192, 0, 2, 7]))
}

#[test]
fn damaged_token_urls_reach_only_allowed_hosts() {
    let client = TokenClient::new(&ALLOWED).unwrap();
    for (i, seed) in
        [TOKEN, "https://[::1]:8443/oauth/token?tenant=t", "https://192.0.2.7/token", "https://AUTH.example.net/token"].iter().enumerate()
    {
        let client = client.clone();
        hammer(&HammerConfig::new(&format!("craft-oauth token URL host {i}"), 4_000), seed.as_bytes(), move |data| {
            let Ok(url) = std::str::from_utf8(data) else { return };
            let result = client.check_host(url);
            let host = url.strip_prefix("https://").map(|rest| host_and_port(rest.split(['/', '?']).next().unwrap_or_default()).0);
            match result {
                Ok(()) => {
                    assert!(host.is_some_and(on_allowlist), "{url:?} was allowed");
                    assert_usable_url(url);
                }
                Err(Error::HostNotAllowed) => assert!(!host.is_some_and(on_allowlist), "{url:?} was refused"),
                Err(Error::Invalid(Field::TokenUrl)) => {}
                Err(other) => panic!("a token URL failed with {other:?}"),
            }
        });
    }
}

#[test]
fn hostile_redirect_uris_are_refused() {
    let accepts = |uri: &str| match AuthorizationFlow::new(endpoints(), uri) {
        Ok(_) => true,
        Err(error) => {
            assert_eq!(error, Error::Invalid(Field::RedirectUri), "{uri:?}");
            false
        }
    };
    let refused = [
        // Scheme: only https, and http on a loopback address (RFC 8252 section 7.3).
        "",
        "auth.example/cb",
        "//auth.example/cb",
        "/cb",
        "javascript:alert(1)",
        "file:///cb",
        "com.example.app:/cb",
        "http:/127.0.0.1:5000/cb",
        "https:/auth.example/cb",
        "https:\\\\auth.example\\cb",
        " https://auth.example/cb",
        // Host: 127.0.0.1 and [::1] as written, and no other spelling or address for http.
        "http://127.0.0.2:5000/cb",
        "http://127.1:5000/cb",
        "http://2130706433:5000/cb",
        "http://0.0.0.0:5000/cb",
        "http://[::]:5000/cb",
        "http://[::ffff:127.0.0.1]:5000/cb",
        "http://127.0.0.1%2eevil.example:5000/cb",
        "https://auth.example%2eevil.example/cb",
        "https://[fe80::1%25eth0]/cb",
        "https://auth.ex\u{430}mple/cb",
        // Port.
        "http://127.0.0.1: 5000/cb",
        "http://127.0.0.1:5000:80/cb",
        "http://127.0.0.1:0x50/cb",
        "http://127.0.0.1:5%30/cb",
        "http://127.0.0.1:\u{665}\u{660}/cb",
        // User information, which would send the browser to another host.
        "http://user@127.0.0.1:5000/cb",
        "http://127.0.0.1:5000@evil.example/cb",
        "http://127.0.0.1:@evil.example/cb",
        "http://127.0.0.1:5000\\@evil.example/cb",
        "https://user:password@auth.example/cb",
        "https://auth.example\\@evil.example/cb",
    ];
    for uri in refused {
        assert!(!accepts(uri), "{uri:?}");
    }
    for base in ["http://127.0.0.1:5000", "http://[::1]:5000", "https://auth.example"] {
        // Absolute URIs (RFC 6749 section 3.1.2), with every character RFC 3986 allows in a path
        // and query, and encoded control characters.
        for tail in ["", "/", "?x=/?:@", "/a-._~!$&'()*+,;=:@b", "/%00%0D%0a%2F", "/../cb"] {
            assert!(accepts(&format!("{base}{tail}")), "{base}{tail:?}");
        }
        // Fragments, control characters, non-ASCII, characters outside RFC 3986 and broken escapes.
        let characters = "#\r\n\0\t\x7f \"<>\\^`{|}[]\u{e9}".chars().map(String::from);
        let escapes = ["%", "%4", "%zz", "%+1", "%%41", "%\u{ff11}1"].map(String::from);
        for tail in characters.chain(escapes) {
            for uri in [format!("{base}/cb{tail}"), format!("{base}/cb?x={tail}"), format!("{base}/{tail}/cb")] {
                assert!(!accepts(&uri), "{uri:?}");
            }
        }
        let longest = format!("{base}/{}", "a".repeat(2047 - base.len()));
        assert!(accepts(&longest), "{} bytes", longest.len());
        assert!(!accepts(&format!("{longest}a")), "{} bytes", longest.len() + 1);
    }
}

#[test]
fn token_url_hosts_at_the_edges() {
    let client = TokenClient::new(&["Auth.Example", "[::1]"]).unwrap();
    for allowed in ["https://auth.example/token", "https://AUTH.EXAMPLE:8443/token?x=1", "https://[::1]:443/token", "https://[0:0::1]/token"] {
        assert_eq!(client.check_host(allowed), Ok(()), "{allowed}");
    }
    for refused in ["https://auth.example.net/token", "https://evil.auth.example/token", "https://[::2]/token", "https://127.0.0.1/token"] {
        assert_eq!(client.check_host(refused), Err(Error::HostNotAllowed), "{refused}");
    }
    for invalid in [
        "http://auth.example/token",
        "https://auth.example:0/token",
        "https://user@auth.example/token",
        "https://[::1/token",
        "https://auth.example/to ken",
        "https://auth.example/to<ken",
        // A URL that is not a token endpoint is refused as one before its host is looked up in the list.
        "https://other.example/to<ken",
        "https://auth.example/token#f",
        "https://auth.example/token?client_id=x",
    ] {
        assert_eq!(client.check_host(invalid), Err(Error::Invalid(Field::TokenUrl)), "{invalid}");
    }
    // A DNS label longer than 63 bytes is not a name a certificate can be checked against.
    let long = format!("{}.example", "a".repeat(64));
    assert!(matches!(TokenClient::new(&[&long]), Err(Error::Invalid(Field::AllowedHost))));
    assert_eq!(client.check_host(&format!("https://{long}/token")), Err(Error::Invalid(Field::TokenUrl)));
    let longest = format!("{}.example", "a".repeat(63));
    assert_eq!(TokenClient::new(&[&longest]).unwrap().check_host(&format!("https://{longest}/token")), Ok(()));
}

#[test]
fn damaged_allowlist_entries_hold_hosts_without_ports() {
    for (i, seed) in ["auth.example", "[2001:db8::1]", "2001:db8::1", "192.0.2.7"].iter().enumerate() {
        hammer(&HammerConfig::new(&format!("craft-oauth allowlist entry {i}"), 4_000), seed.as_bytes(), |data| {
            let Ok(entry) = std::str::from_utf8(data) else { return };
            match TokenClient::new(&[entry]) {
                Ok(client) => {
                    let bracketed = entry.strip_prefix('[').and_then(|rest| rest.strip_suffix(']'));
                    let ip = bracketed.unwrap_or(entry).parse::<IpAddr>().ok();
                    assert!(ip.is_some() || !entry.contains(':'), "{entry:?} was accepted with a port");
                    // The host the entry names is reachable through a URL that writes it.
                    let url = match ip {
                        Some(IpAddr::V6(ip)) => format!("https://[{ip}]/token"),
                        Some(IpAddr::V4(ip)) => format!("https://{ip}/token"),
                        None => format!("https://{entry}/token"),
                    };
                    assert_eq!(client.check_host(&url), Ok(()), "{entry:?} does not allow {url}");
                }
                Err(Error::Invalid(Field::AllowedHost)) => {}
                Err(other) => panic!("an allowlist entry failed with {other:?}"),
            }
        });
    }
}

#[test]
fn allowlist_entries_with_ports_are_refused() {
    for refused in ["auth.example:443", "[::1]:443", "192.0.2.7:443", "auth.example:", "user@auth.example", "[::1", ""] {
        assert!(matches!(TokenClient::new(&[refused]), Err(Error::Invalid(Field::AllowedHost))), "{refused}");
    }
}

#[test]
fn endpoints_with_text_outside_rfc_3986_are_refused() {
    for tail in ["\\", "\"", "<b>", "{x}", "|", "[", "%", "%zz", "%+1"] {
        let url = format!("https://auth.example/a{tail}");
        assert_eq!(Endpoints::new(&url, TOKEN, CLIENT, &[], &[]).map(|_| ()), Err(Error::Invalid(Field::AuthorizeUrl)), "{url}");
        assert_eq!(Endpoints::new(AUTHORIZE, &url, CLIENT, &[], &[]).map(|_| ()), Err(Error::Invalid(Field::TokenUrl)), "{url}");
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
            let redirect = next();
            let Ok(endpoints) = Endpoints::new(authorize, token, client, &scopes, &extra) else { return };
            for url in [endpoints.authorize_url(), endpoints.token_url()] {
                assert!(url.starts_with("https://") && is_uri_text(url), "an accepted endpoint is not a usable https URL");
            }
            let flow = match AuthorizationFlow::new(endpoints.clone(), redirect) {
                Ok(flow) => {
                    assert_usable_redirect(redirect);
                    flow
                }
                Err(error) => {
                    assert_eq!(error, Error::Invalid(Field::RedirectUri));
                    AuthorizationFlow::new(endpoints, "http://127.0.0.1:5000/callback").unwrap()
                }
            };
            let url = flow.authorization_url();
            assert!(printable(&url), "the authorization URL has characters a browser would rewrite");
            assert_eq!(param(&url, "redirect_uri").as_deref(), Some(flow.redirect_uri()), "the authorization URL sends another redirect URI");
            let mut names: Vec<String> = params(&url).into_iter().map(|(name, _)| name).collect();
            for name in SET_BY_THE_FLOW {
                assert!(names.iter().any(|sent| sent == name), "the authorization URL has no {name}");
            }
            names.sort_unstable();
            assert!(names.windows(2).all(|pair| pair[0] != pair[1]), "the authorization URL repeats a parameter");
        });
    }
}
