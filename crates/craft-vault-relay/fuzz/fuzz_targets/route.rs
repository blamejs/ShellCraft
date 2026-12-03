#![no_main]

use craft_vault_relay::{Method, Route};
use libfuzzer_sys::fuzz_target;

// A path that parses prints back as the same bytes, for every method.
fuzz_target!(|path: &[u8]| {
    let Ok(path) = std::str::from_utf8(path) else { return };
    for method in [Method::Get, Method::Put, Method::Post] {
        if let Ok(route) = Route::parse(method, path) {
            assert_eq!(route.path(), path);
            assert_eq!(route.method(), method);
        }
    }
});
