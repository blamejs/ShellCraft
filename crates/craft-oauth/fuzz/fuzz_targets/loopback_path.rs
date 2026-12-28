#![no_main]

use craft_oauth::fuzzing::accepts_loopback_path;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &str| {
    if !accepts_loopback_path(data) {
        return;
    }
    assert!(data.len() <= 256);
    if data == "/" {
        return;
    }
    let rest = data.strip_prefix('/').expect("a listener path starts with a slash");
    for segment in rest.split('/') {
        assert!(!matches!(segment, "" | "." | ".."));
        assert!(segment.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte)));
    }
});
