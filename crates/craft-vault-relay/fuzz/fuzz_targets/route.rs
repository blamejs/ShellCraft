#![no_main]

use craft_vault_relay::{Method, Route};
use libfuzzer_sys::fuzz_target;

// A method name that parses prints back as the same bytes, and a path that parses prints back as
// the same bytes, for every method. The whole input is read as each.
fuzz_target!(|path: &[u8]| {
    let Ok(path) = std::str::from_utf8(path) else { return };
    if let Some(method) = Method::parse(path) {
        assert_eq!(method.as_str(), path);
    }
    for method in [Method::Get, Method::Put, Method::Post] {
        if let Ok(route) = Route::parse(method, path) {
            assert_eq!(route.path(), path);
            assert_eq!(route.method(), method);
        }
    }
});
