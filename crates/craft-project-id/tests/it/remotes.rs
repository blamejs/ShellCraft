use craft_project_id::{UrlError, normalize_remote};

#[test]
fn every_form_of_one_remote_is_the_same_remote() {
    let forms = [
        "https://example.com/team/app.git",
        "https://Example.COM/team/app",
        "https://example.com:443/team/app/",
        "https://user:secret@example.com/team/app.git",
        "http://example.com/team/app",
        "git@example.com:team/app.git",
        "example.com:/team/app",
        "[git@example.com:22]:team/app.git",
        "ssh://git@example.com/team/app",
        "ssh://git@example.com:22/team/app.git",
        "git+ssh://git@EXAMPLE.com/team//app",
        "git://example.com/team/app.git",
        "  https://example.com./team/app.git\n",
    ];
    let first = normalize_remote(forms[0]).unwrap();
    for form in forms {
        assert_eq!(normalize_remote(form).unwrap(), first, "{form}");
    }
}

#[test]
fn different_repositories_stay_apart() {
    let base = normalize_remote("https://example.com/team/app").unwrap();
    for other in [
        "https://example.com/team/app-fork",
        "https://example.com/other/app",
        "https://example.org/team/app",
        "https://example.com:8443/team/app",
        "ssh://git@example.com:2222/team/app",
        "[git@example.com:2222]:team/app",
        "git@example.com:app",
        "git@example.com:~/team/app",
    ] {
        assert_ne!(normalize_remote(other).unwrap(), base, "{other}");
    }
}

#[test]
fn home_folder_paths_match_across_forms() {
    let scp = normalize_remote("host.example:~/repo.git").unwrap();
    assert_eq!(normalize_remote("ssh://host.example/~/repo").unwrap(), scp);
    assert_ne!(normalize_remote("host.example:repo").unwrap(), scp);
    assert_eq!(normalize_remote("ssh://host.example/~alice/repo").unwrap(), normalize_remote("host.example:~alice/repo").unwrap());
}

#[test]
fn every_spelling_of_an_ipv6_host_is_one_host() {
    let url = normalize_remote("ssh://git@[2001:DB8::1]:22/team/app").unwrap();
    assert!(url.host().starts_with('['));
    for other in
        ["git@[2001:db8::1]:/team/app", "https://[2001:db8::1]/team/app", "https://[2001:0db8:0:0:0:0:0:1]/team/app", "[2001:db8:0::1]:/team/app"]
    {
        assert_eq!(normalize_remote(other).unwrap(), url, "{other}");
    }
    for bad in ["https://[:::]/team/app", "https://[2001:db8::1%25eth0]/team/app", "https://[example.com]/team/app"] {
        assert_eq!(normalize_remote(bad), Err(UrlError::Host), "{bad}");
    }
}

#[test]
fn escapes_are_decoded_in_urls_and_kept_in_the_scp_form() {
    let url = normalize_remote("ssh://host.example/team/%61pp.git").unwrap();
    assert_eq!(url, normalize_remote("host.example:team/app").unwrap());
    assert_ne!(url, normalize_remote("host.example:team/%61pp").unwrap());
    // A `%` that starts no escape is kept.
    assert_eq!(normalize_remote("https://host.example/team/100%zz").unwrap(), normalize_remote("host.example:team/100%zz").unwrap());
    assert_eq!(normalize_remote("https://host.example/team/%ff"), Err(UrlError::Encoding));
    assert_eq!(normalize_remote("https://host.example/team/a%00"), Err(UrlError::Control));
}

#[test]
fn escaped_slashes_and_literal_percent_signs_stay_distinct() {
    let split = normalize_remote("https://host.example/team/app.git").unwrap();
    let joined = normalize_remote("https://host.example/team%2Fapp.git").unwrap();
    assert_ne!(joined, split);
    assert_eq!(joined.path(), "team%2Fapp");
    for scheme in ["http", "https"] {
        assert_eq!(normalize_remote(&format!("{scheme}://host.example/team%2fapp")).unwrap(), joined);
        assert_eq!(normalize_remote(&format!("{scheme}://host.example/team%2Fapp")).unwrap(), joined);
    }
    for scheme in ["ssh", "git+ssh", "ssh+git", "git"] {
        assert_eq!(normalize_remote(&format!("{scheme}://host.example/team%2Fapp")).unwrap(), split);
    }

    let percent = normalize_remote("https://host.example/team/50%25off").unwrap();
    assert_eq!(percent.path(), "team/50%25off");
    assert_eq!(percent, normalize_remote("host.example:team/50%off").unwrap());
    assert_eq!(percent, normalize_remote("ssh://host.example/team/50%25off").unwrap());
    assert_ne!(percent, normalize_remote("https://host.example/team/50off").unwrap());

    let literal_escape = normalize_remote("https://host.example/a%252Fb").unwrap();
    assert_eq!(literal_escape.path(), "a%252Fb");
    assert_ne!(literal_escape, normalize_remote("https://host.example/a%2Fb").unwrap());
    assert_eq!(literal_escape, normalize_remote("host.example:a%2Fb").unwrap());
}

#[test]
fn credentials_never_reach_the_normalized_form() {
    let url = normalize_remote("https://alice:hunter2-token@example.com/team/app").unwrap();
    let shown = url.to_string();
    assert!(!shown.contains("hunter2") && !shown.contains("alice"), "{shown}");
}

#[test]
fn paths_on_this_machine_are_not_remotes() {
    for local in ["/srv/git/app.git", "../app", "./app", "app", r"C:\repos\app", "C:/repos/app", "d:app", "file:///srv/git/app.git", "./a:b"] {
        assert_eq!(normalize_remote(local), Err(UrlError::LocalPath), "{local}");
    }
}

#[test]
fn malformed_remotes_are_refused() {
    for bad in [
        "",
        "   ",
        "ftp://example.com/app",
        "https://example.com",
        "https://example.com/",
        "https:///team/app",
        "https://example.com:0/app",
        "https://example.com:70000/app",
        "https://example.com:12a/app",
        "https://exa mple.com/app",
        "https://example.com/team/../app",
        "https://example.com/team/app?x=1",
        "https://ex%41mple.com/app",
        "host:",
        "host:~",
        "host:.git",
    ] {
        assert!(normalize_remote(bad).is_err(), "{bad:?}");
    }
    assert_eq!(normalize_remote(&format!("https://example.com/{}", "a".repeat(5000))), Err(UrlError::TooLong));
}
