#![no_main]

use libfuzzer_sys::fuzz_target;

// A remote URL that normalizes has a host and a path, and keeps no user name or password.
fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    if let Ok(url) = craft_project_id::normalize_remote(text) {
        assert!(!url.host().is_empty() && !url.path().is_empty());
        assert!(!url.host().contains('@'));
    }
});
