#![no_main]

use craft_oauth::{AuthorizationFlow, Endpoints};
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

// Provider data, one field per line: the authorization endpoint, the token endpoint, the client
// id, the scopes separated by spaces, and the extra parameters as `name=value` joined by `&`.
// Accepted endpoints are https URLs without a fragment, and the authorization URL carries each
// parameter the flow sets and repeats none.
fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let mut lines = text.split('\n');
    let mut next = || lines.next().unwrap_or_default();
    let (authorize, token, client, scopes) = (next(), next(), next(), items(next(), ' '));
    let extra: Vec<(&str, &str)> = items(next(), '&').into_iter().map(|pair| pair.split_once('=').unwrap_or((pair, ""))).collect();
    let Ok(endpoints) = Endpoints::new(authorize, token, client, &scopes, &extra) else { return };
    for url in [endpoints.authorize_url(), endpoints.token_url()] {
        assert!(url.starts_with("https://") && !url.contains('#') && printable(url));
    }
    let Ok(flow) = AuthorizationFlow::new(endpoints, "http://127.0.0.1:5000/callback") else { return };
    let url = flow.authorization_url();
    assert!(printable(&url));
    let query = url.split_once('?').map_or("", |(_, query)| query);
    let mut names: Vec<String> = form_urlencoded::parse(query.as_bytes()).map(|(name, _)| name.into_owned()).collect();
    for name in SET_BY_THE_FLOW {
        assert!(names.iter().any(|sent| sent == name));
    }
    names.sort_unstable();
    assert!(names.windows(2).all(|pair| pair[0] != pair[1]));
});
