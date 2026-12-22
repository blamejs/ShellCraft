#![no_main]

#[path = "../../tests/it/git_host.rs"]
mod git_host;

use git_host::git_host;
use libfuzzer_sys::fuzz_target;

fn check(text: &str) {
    if let Ok(url) = craft_project_id::normalize_remote(text) {
        assert!(!url.host().is_empty() && !url.path().is_empty());
        assert!(!url.host().contains('@'));
        if let Some(host) = git_host(text) {
            assert_eq!(url.host(), host, "{text}");
        }
    }
}

// A remote URL that normalizes has a host and a path, keeps no user name or password, and names the
// host Git connects to. The input is read as a whole URL and as the user name and the path of one.
fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    check(text);
    check(&format!("ssh://{text}@host.example/team/app"));
    check(&format!("ssh://git@host.example/{text}/app"));
    check(&format!("{text}@host.example:team/app"));
    check(&format!("git@host.example:{text}/app"));
});
