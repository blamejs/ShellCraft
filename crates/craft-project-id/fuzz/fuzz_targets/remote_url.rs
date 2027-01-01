#![no_main]

use libfuzzer_sys::fuzz_target;

#[path = "../../tests/it/git_host.rs"]
mod git_host;

// A remote URL that normalizes has a path and the host and port Git connects to, and its host holds no
// user name. The input is read as a whole URL and as the user name, the host and the path of one.
fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    git_host::check(text);
    for scheme in ["https", "ssh", "git"] {
        git_host::check(&format!("{scheme}://{text}@host.example/team/app"));
        git_host::check(&format!("{scheme}://{text}/team/app"));
        git_host::check(&format!("{scheme}://host.example/{text}/app"));
    }
    git_host::check(&format!("{text}@host.example:team/app"));
    git_host::check(&format!("git@{text}:team/app"));
    git_host::check(&format!("[{text}]:team/app"));
    git_host::check(&format!("git@host.example:{text}/app"));
});
