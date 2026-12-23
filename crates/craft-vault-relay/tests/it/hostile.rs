//! Damaged paths, header values and record lists: every parser fails cleanly, and what it accepts
//! prints back as the input.

use craft_testkit::hostile::{HammerConfig, hammer};
use craft_vault_relay::frame;
use craft_vault_relay::{Authorization, DeviceId, Environment, Method, Request, Route, Verifier, body_hash, sign};
use ed25519_dalek::SigningKey;

use crate::every_route;

#[test]
fn damaged_record_lists_fail_cleanly() {
    let list = frame::join([&b"first entry"[..], &[0x5a; 300], b"x"]);
    hammer(&HammerConfig::new("record list", 5_000), &list, |bytes| {
        if let Ok(records) = frame::split(bytes, 4) {
            assert!(records.len() <= 4);
            assert_eq!(frame::join(records.iter().copied()), bytes);
        }
    });
}

#[test]
fn damaged_paths_fail_cleanly() {
    for route in every_route() {
        let path = route.path();
        hammer(&HammerConfig::new(&path, 2_000), path.as_bytes(), |bytes| {
            let Ok(path) = std::str::from_utf8(bytes) else { return };
            for method in [Method::Get, Method::Put, Method::Post] {
                if let Ok(route) = Route::parse(method, path) {
                    assert_eq!(route.path(), path);
                }
            }
        });
    }
}

#[test]
fn damaged_method_names_fail_cleanly() {
    for method in [Method::Get, Method::Put, Method::Post] {
        let name = method.as_str();
        hammer(&HammerConfig::new(name, 2_000), name.as_bytes(), |bytes| {
            let Ok(name) = std::str::from_utf8(bytes) else { return };
            if let Some(method) = Method::parse(name) {
                assert_eq!(method.as_str(), name);
            }
        });
    }
}

#[test]
fn damaged_headers_fail_cleanly() {
    let key = SigningKey::from_bytes(&[7; 32]);
    let route = every_route().remove(0);
    let request = Request { environment: Environment::Production, host: "vault.example", route: &route, body_hash: body_hash(b"entry") };
    let header = sign(&key, DeviceId::from_bytes([0x11; 16]), &request, 1_800_000_000, 9).unwrap().header_value();
    let verifier = Verifier::new(Environment::Production, "vault.example").unwrap();
    let public = key.verifying_key();
    hammer(&HammerConfig::new("authorization header", 5_000), header.as_bytes(), move |bytes| {
        let Ok(value) = std::str::from_utf8(bytes) else { return };
        if let Ok(auth) = Authorization::parse(value) {
            assert_eq!(auth.header_value(), value);
            let _ = verifier.check(&route, b"entry", &auth, &public, 1_800_000_000, 0);
        }
    });
}
