#![no_main]

use craft_oauth::{AuthorizationFlow, Endpoints, Error, Field};
use libfuzzer_sys::fuzz_target;

/// Parameters every authorization request carries once.
const SET_BY_THE_FLOW: [&str; 6] = ["response_type", "client_id", "redirect_uri", "state", "code_challenge", "code_challenge_method"];

fn printable(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| (0x20..0x7f).contains(&byte))
}

/// Splits a line at `separator`, with an empty line giving no items.
fn items(line: &str, separator: char) -> Vec<&str> {
    if line.is_empty() { Vec::new() } else { line.split(separator).collect() }
}

/// Whether a URL has only characters RFC 3986 allows, without a fragment, and has two hex digits
/// after each `%`.
fn is_uri_text(url: &str) -> bool {
    url.bytes().all(|byte| byte.is_ascii_graphic() && !br##"#"<>\^`{|}"##.contains(&byte))
        && url.split('%').skip(1).all(|rest| rest.len() >= 2 && rest.bytes().take(2).all(|byte| byte.is_ascii_hexdigit()))
}

/// Whether a redirect URI is an `https` URL without user information, or `http` on a loopback
/// address with its port in plain decimal, read without the crate.
fn usable_redirect(uri: &str) -> bool {
    let authority = uri.split_once("://").map_or("", |(_, rest)| rest.split(['/', '?']).next().unwrap_or_default());
    let loopback = uri.strip_prefix("http://127.0.0.1:").or_else(|| uri.strip_prefix("http://[::1]:"));
    let origin = match loopback {
        Some(rest) => {
            let port = rest.split(['/', '?']).next().unwrap_or_default();
            port.parse::<u16>().is_ok_and(|number| number != 0 && number.to_string() == port)
        }
        None => uri.starts_with("https://"),
    };
    origin && uri.len() <= 2048 && is_uri_text(uri) && !authority.is_empty() && !authority.contains(['@', '%'])
}

/// Starts a flow for `uri`, which is refused as a redirect URI or is a usable one.
fn start(endpoints: Endpoints, uri: &str) -> Option<AuthorizationFlow> {
    match AuthorizationFlow::new(endpoints, uri) {
        Ok(flow) => {
            assert!(usable_redirect(uri) && flow.redirect_uri() == uri);
            Some(flow)
        }
        Err(error) => {
            assert_eq!(error, Error::Invalid(Field::RedirectUri));
            None
        }
    }
}

// The bytes alone as a redirect URI, and then as provider data, one field per line: the
// authorization endpoint, the token endpoint, the client id, the scopes separated by spaces, the
// extra parameters as `name=value` joined by `&`, and the redirect URI. Accepted endpoints are https
// URLs without a fragment, and the authorization URL carries each parameter the flow sets and
// repeats none.
fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    if let Ok(endpoints) = Endpoints::new("https://auth.example/authorize", "https://auth.example/token", "fuzz", &[], &[]) {
        start(endpoints, text);
    }
    let mut lines = text.split('\n');
    let mut next = || lines.next().unwrap_or_default();
    let (authorize, token, client, scopes) = (next(), next(), next(), items(next(), ' '));
    let extra: Vec<(&str, &str)> = items(next(), '&').into_iter().map(|pair| pair.split_once('=').unwrap_or((pair, ""))).collect();
    let redirect = next();
    let Ok(endpoints) = Endpoints::new(authorize, token, client, &scopes, &extra) else { return };
    for url in [endpoints.authorize_url(), endpoints.token_url()] {
        assert!(url.starts_with("https://") && is_uri_text(url));
    }
    // A refused redirect URI leaves the authorization URL to be checked with a usable one.
    let Some(flow) = start(endpoints.clone(), redirect).or_else(|| start(endpoints, "http://127.0.0.1:5000/callback")) else { return };
    let url = flow.authorization_url();
    assert!(printable(&url));
    let query = url.split_once('?').map_or("", |(_, query)| query);
    assert!(form_urlencoded::parse(query.as_bytes()).any(|(name, value)| name == "redirect_uri" && value == flow.redirect_uri()));
    let mut names: Vec<String> = form_urlencoded::parse(query.as_bytes()).map(|(name, _)| name.into_owned()).collect();
    for name in SET_BY_THE_FLOW {
        assert!(names.iter().any(|sent| sent == name));
    }
    names.sort_unstable();
    assert!(names.windows(2).all(|pair| pair[0] != pair[1]));
});
