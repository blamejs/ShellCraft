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
fn ssh_and_git_urls_decode_the_host_and_port() {
    let plain = normalize_remote("ssh://host.example/team/app").unwrap();
    for scheme in ["ssh", "git+ssh", "ssh+git"] {
        assert_eq!(normalize_remote(&format!("{scheme}://host.example:%32%32/team/app")).unwrap(), plain);
        assert_eq!(normalize_remote(&format!("{scheme}://h%6Fst.example/team/app")).unwrap(), plain);
        assert_eq!(normalize_remote(&format!("{scheme}://git@H%4fST.example/team/app")).unwrap(), plain);
    }
    let other_port = normalize_remote("ssh://host.example:%32%32%32%32/team/app").unwrap();
    assert_eq!(other_port, normalize_remote("ssh://host.example:2222/team/app").unwrap());
    assert_ne!(other_port, plain);
    assert_eq!(normalize_remote("git://host.example:%39%34%31%38/team/app").unwrap(), normalize_remote("git://host.example/team/app").unwrap());
    assert_eq!(normalize_remote("ssh://[2001:db8::%31]/team/app").unwrap(), normalize_remote("ssh://[2001:db8::1]/team/app").unwrap());
}

#[test]
fn escaped_delimiters_in_an_ssh_or_git_user_name_are_refused() {
    for escape in ["%2F", "%2f", "%40", "%3A", "%5B", "%5D", "%00", "%0A", "%7F"] {
        for scheme in ["ssh", "git+ssh", "ssh+git", "git"] {
            for user in [format!("evil{escape}"), format!("evil{escape}:secret"), format!("evil:se{escape}cret"), format!("%%{escape}")] {
                let url = format!("{scheme}://{user}@host.example/team/app");
                assert_eq!(normalize_remote(&url), Err(UrlError::Host), "{url}");
            }
        }
    }
    // Other escapes in the user name are accepted, and an escape is decoded once.
    let plain = normalize_remote("ssh://host.example/team/app").unwrap();
    for user in ["g%69t", "evil%252F", "%zz", "a%20b", "%C3%A9"] {
        assert_eq!(normalize_remote(&format!("ssh://{user}@host.example/team/app")).unwrap(), plain, "{user}");
    }
    // HTTP and HTTPS user names are not checked.
    assert_eq!(normalize_remote("https://evil%2F@host.example/team/app").unwrap().host(), "host.example");
}

#[test]
fn delimiters_in_a_user_name_are_refused() {
    for user in ["git@[other.example]", "[other.example]", "[2001:db8::2]", "a@b", "a]b", "a[b"] {
        for scheme in ["ssh", "git+ssh", "ssh+git", "git"] {
            let url = format!("{scheme}://{user}@host.example/team/app");
            assert_eq!(normalize_remote(&url), Err(UrlError::Host), "{url}");
        }
        let scp = format!("{user}@host.example:team/app");
        assert_eq!(normalize_remote(&scp), Err(UrlError::Host), "{scp}");
        let in_brackets = format!("[{user}@host.example]:team/app");
        assert_eq!(normalize_remote(&in_brackets), Err(UrlError::Host), "{in_brackets}");
    }
    for scp in ["a@[b@host.example]:team/app", "a@b@[host.example]:team/app", "[a@[host.example]:team/app"] {
        assert_eq!(normalize_remote(scp), Err(UrlError::Host), "{scp}");
    }
    // Git reads a `/` before the first `:` as part of a local path.
    assert_eq!(normalize_remote("[u/x@host.example]:team/app"), Err(UrlError::LocalPath));
    // HTTP and HTTPS read the host after the first `@`, wherever a bracket is.
    let https = normalize_remote("https://user:p[w]@host.example/team/app").unwrap();
    assert_eq!(https.host(), "host.example");
    assert_eq!(normalize_remote("https://a@b@host.example/team/app"), Err(UrlError::Host));
}

#[test]
fn a_bracketed_host_later_in_the_url_is_refused_where_git_reads_it() {
    for url in [
        "ssh://host.example/a@[other.example]/app",
        "ssh://git@host.example/a@[other.example]/app",
        "git://host.example/a@[other.example]/app",
        "ssh://host.example/a%40%5Bother.example%5D/app",
        "ssh://[2001:db8::1]/a@[other.example]/app",
        "host.example:a@[other.example]:app",
        "git@host.example:a@[other.example]:app",
        "user:x@[other.example]:app",
        "[2001:db8::1]:team/a@[b",
    ] {
        assert_eq!(normalize_remote(url), Err(UrlError::Host), "{url}");
    }
    // Git reads the first `@[`, and only when a `]` follows. HTTP URLs do not follow this rule.
    for (url, host) in [
        ("ssh://git@[2001:db8::1]/a@[b]/app", "[2001:db8::1]"),
        ("git@[2001:db8::1]:a@[b]/app", "[2001:db8::1]"),
        ("git@[host.example]:a@[b]/app", "host.example"),
        ("ssh://host.example/a@[b/app", "host.example"),
        ("host.example:a@[b/app", "host.example"),
        ("[host.example]:a@[b/app", "host.example"),
        ("https://host.example/a@[b]/app", "host.example"),
    ] {
        assert_eq!(normalize_remote(url).unwrap().host(), host, "{url}");
    }
    // A Windows path is a local path whatever its names hold.
    assert_eq!(normalize_remote(r"C:\work\a@[b]:c"), Err(UrlError::LocalPath));
}

#[test]
fn escaped_delimiters_in_a_host_are_refused() {
    for escape in ["%2F", "%2f", "%40", "%3A", "%5B", "%5D", "%25", "%3F", "%23", "%5C", "%00", "%0A", "%20", "%7F", "%C3%A9"] {
        for scheme in ["ssh", "git+ssh", "ssh+git", "git", "http", "https"] {
            let url = format!("{scheme}://host{escape}evil.example/team/app");
            assert_eq!(normalize_remote(&url), Err(UrlError::Host), "{url}");
        }
    }
    assert_eq!(normalize_remote("ssh://host.example:%32%2F2/team/app"), Err(UrlError::Host));
    assert_eq!(normalize_remote("ssh://host.example:%41/team/app"), Err(UrlError::Port));
    assert_eq!(normalize_remote("ssh://host.example:%30/team/app"), Err(UrlError::Port));
    // A `%` that starts no valid escape is kept, and an escape is decoded once.
    assert_eq!(normalize_remote("ssh://host%zz.example/team/app"), Err(UrlError::Host));
    assert_eq!(normalize_remote("ssh://host.example:2%2/team/app"), Err(UrlError::Port));
    assert_eq!(normalize_remote("ssh://h%256Fst.example/team/app"), Err(UrlError::Host));
    assert_eq!(normalize_remote("https://h%256Fst.example/team/app"), Err(UrlError::Host));
    // HTTP and HTTPS ports, and the host of the `scp` form, are not decoded.
    assert_eq!(normalize_remote("https://host.example:%34%34%33/team/app"), Err(UrlError::Port));
    assert_eq!(normalize_remote("https://h%6Fst.example:%34%34%33/team/app"), Err(UrlError::Port));
    assert_eq!(normalize_remote("git@h%6Fst.example:team/app"), Err(UrlError::Host));
}

#[test]
fn http_and_https_urls_decode_the_host() {
    for scheme in ["http", "https"] {
        let plain = normalize_remote(&format!("{scheme}://host.example/team/app")).unwrap();
        assert_eq!(normalize_remote(&format!("{scheme}://h%6Fst.example/team/app")).unwrap(), plain);
        assert_eq!(normalize_remote(&format!("{scheme}://git@H%4fST.example/team/app")).unwrap(), plain);
        let with_port = normalize_remote(&format!("{scheme}://h%6Fst.example:8443/team/app")).unwrap();
        assert_eq!(with_port, normalize_remote(&format!("{scheme}://host.example:8443/team/app")).unwrap());
    }
    // An escaped `:` is not read as the port separator.
    assert_eq!(normalize_remote("https://host.example%3A8443/team/app"), Err(UrlError::Host));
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
    // A user name before a one-letter host makes it a remote, as it does for Git.
    assert_eq!(normalize_remote("git@x:team/app.git").unwrap(), normalize_remote("ssh://git@x/team/app.git").unwrap());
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
        "https://ex%2Fmple.com/app",
        "host:",
        "host:~",
        "host:.git",
    ] {
        assert!(normalize_remote(bad).is_err(), "{bad:?}");
    }
    assert_eq!(normalize_remote(&format!("https://example.com/{}", "a".repeat(5000))), Err(UrlError::TooLong));
}
