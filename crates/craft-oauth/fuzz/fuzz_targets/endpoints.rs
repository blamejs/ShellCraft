#![no_main]

use craft_oauth::Endpoints;
use libfuzzer_sys::fuzz_target;

const RESERVED: [&str; 7] = ["response_type", "client_id", "redirect_uri", "scope", "state", "code_challenge", "code_challenge_method"];

// A provider URL, as the authorization endpoint and as the token endpoint. An accepted URL is an
// `https` URL of at most 2048 printable ASCII bytes without a fragment, whose port, when it has
// one, is a number from 1 to 65535, and an accepted authorization endpoint's query holds no
// parameter the flow sets itself and no parameter twice.
fuzz_target!(|data: &[u8]| {
    let Ok(url) = std::str::from_utf8(data) else { return };
    let check = |url: &str| {
        assert!(url.len() <= 2048 && url.bytes().all(|byte| byte > 0x20 && byte < 0x7f) && !url.contains('#'));
        let Some(rest) = url.strip_prefix("https://") else { panic!("an accepted URL is not https") };
        let authority = rest.split(['/', '?']).next().unwrap_or_default();
        let port = match authority.strip_prefix('[') {
            Some(rest) => {
                let Some((host, suffix)) = rest.split_once(']') else { panic!("an IPv6 host without its bracket") };
                assert!(host.parse::<std::net::Ipv6Addr>().is_ok());
                suffix.strip_prefix(':')
            }
            None => authority.split_once(':').map(|(_, port)| port),
        };
        if let Some(port) = port {
            assert!(!port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()));
            assert!(port.parse::<u16>().is_ok_and(|port| port != 0));
        }
    };
    if let Ok(endpoints) = Endpoints::new(url, "https://auth.example/token", "fuzz", &[], &[]) {
        check(endpoints.authorize_url());
        let query = url.split_once('?').map_or("", |(_, query)| query);
        let mut names: Vec<String> = form_urlencoded::parse(query.as_bytes()).map(|(name, _)| name.into_owned()).collect();
        assert!(names.iter().all(|name| !RESERVED.contains(&name.as_str())));
        names.sort_unstable();
        assert!(names.windows(2).all(|pair| pair[0] != pair[1]));
    }
    if let Ok(endpoints) = Endpoints::new("https://auth.example/authorize", url, "fuzz", &[], &[]) {
        check(endpoints.token_url());
    }
});
