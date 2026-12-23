#![no_main]

use std::net::{IpAddr, Ipv6Addr};
use std::sync::LazyLock;

use craft_oauth::{AuthorizationFlow, Endpoints, Error, Field, Proxy, TokenClient};
use libfuzzer_sys::fuzz_target;

const AUTHORIZE: &str = "https://auth.example/authorize";
const TOKEN: &str = "https://auth.example/token";

static CLIENT: LazyLock<TokenClient> = LazyLock::new(|| match TokenClient::new(&["auth.example", "::1", "192.0.2.7"]) {
    Ok(client) => client,
    Err(error) => panic!("the fuzz allowlist was refused: {error:?}"),
});

/// An accepted URL has only printable ASCII, no fragment, and no user information.
fn usable(url: &str) -> bool {
    let authority = url.split_once("://").map_or("", |(_, rest)| rest.split(['/', '?']).next().unwrap_or_default());
    url.len() <= 2048 && url.bytes().all(|byte| byte > 0x20 && byte < 0x7f) && !url.contains('#') && !authority.is_empty() && !authority.contains('@')
}

/// Whether the host of `authority`, read without the crate, is on [`CLIENT`]'s allowlist.
fn on_allowlist(authority: &str) -> bool {
    let host = match authority.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
        Some((host, _)) => host,
        None => authority.split(':').next().unwrap_or_default(),
    };
    host.eq_ignore_ascii_case("auth.example")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip == IpAddr::from(Ipv6Addr::LOCALHOST) || ip == IpAddr::from([192, 0, 2, 7]))
}

/// Whether `host`, read without the crate, is an IP address, an IPv6 address in brackets, or a DNS
/// name within the length limits of DNS.
fn proxy_host(host: &str) -> bool {
    if let Some(rest) = host.strip_prefix('[') {
        return rest.strip_suffix(']').is_some_and(|ip| ip.parse::<Ipv6Addr>().is_ok());
    }
    let label = |label: &str| (1..=63).contains(&label.len()) && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    host.parse::<IpAddr>().is_ok() || (host.len() <= 253 && host.split('.').all(label))
}

// The same bytes as an authorization endpoint, a token endpoint, a redirect URI, an allowlist entry,
// a proxy host and a token URL checked against an allowlist. Each is accepted with the checks the crate
// documents, or refused with the error for its field.
fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    match Endpoints::new(text, TOKEN, "fuzz", &["a"], &[]) {
        Ok(_) => assert!(text.starts_with("https://") && usable(text)),
        // A parameter repeated in the endpoint's own query is refused as an extra parameter.
        Err(error) => assert!(matches!(error, Error::Invalid(Field::AuthorizeUrl | Field::ExtraParam))),
    }
    match Endpoints::new(AUTHORIZE, text, "fuzz", &["a"], &[]) {
        Ok(endpoints) => {
            assert!(text.starts_with("https://") && usable(text));
            match AuthorizationFlow::new(endpoints, text) {
                Ok(flow) => assert_eq!(flow.redirect_uri(), text),
                Err(error) => panic!("a token URL Endpoints accepted is refused as a redirect URI: {error:?}"),
            }
        }
        Err(error) => assert_eq!(error, Error::Invalid(Field::TokenUrl)),
    }
    if let Ok(endpoints) = Endpoints::new(AUTHORIZE, TOKEN, "fuzz", &["a"], &[]) {
        match AuthorizationFlow::new(endpoints, text) {
            Ok(_) => {
                assert!(usable(text) && (text.starts_with("https://") || text.starts_with("http://127.0.0.1:") || text.starts_with("http://[::1]:")));
                if let Some(tail) = text.strip_prefix("http://127.0.0.1:").or_else(|| text.strip_prefix("http://[::1]:")) {
                    let port = tail.split(['/', '?']).next().unwrap_or_default();
                    let decimal = !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit());
                    assert!(decimal && port.parse::<u16>().is_ok_and(|port| port != 0), "an accepted redirect URI has port {port:?}");
                }
            }
            Err(error) => assert_eq!(error, Error::Invalid(Field::RedirectUri)),
        }
    }
    match TokenClient::new(&[text]) {
        Ok(_) => {
            let bracketed = text.strip_prefix('[').and_then(|rest| rest.strip_suffix(']'));
            assert!(bracketed.unwrap_or(text).parse::<IpAddr>().is_ok() || !text.contains(':'), "an allowlist entry has a port");
        }
        Err(error) => assert_eq!(error, Error::Invalid(Field::AllowedHost)),
    }
    match Proxy::new(text, 8080) {
        Ok(_) => assert!(proxy_host(text), "an accepted proxy host is not an address or a DNS name"),
        Err(error) => assert!(error == Error::Invalid(Field::Proxy) && text.parse::<IpAddr>().is_err(), "an address was refused as a proxy host"),
    }
    let allowed = text.strip_prefix("https://").is_some_and(|rest| on_allowlist(rest.split(['/', '?']).next().unwrap_or_default()));
    match CLIENT.check_host(text) {
        Ok(()) => assert!(allowed && usable(text), "a token URL off the allowlist was allowed"),
        Err(Error::HostNotAllowed) => assert!(!allowed, "a token URL on the allowlist was refused"),
        Err(error) => assert_eq!(error, Error::Invalid(Field::TokenUrl)),
    }
});
