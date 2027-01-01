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
        "https://example.com./team/app.git",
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
    // `~/` is the home folder of the user who logs in, and `~alice/` is the one of alice.
    let alice = normalize_remote("host.example:~alice/repo").unwrap();
    for same in [
        "ssh://host.example/~alice/repo",
        "alice@host.example:~/repo",
        "[alice@host.example:22]:/~/repo.git",
        "ssh://al%69ce@host.example/%7E/repo",
        "bob@host.example:~alice/repo",
    ] {
        assert_eq!(normalize_remote(same).unwrap(), alice, "{same}");
    }
    assert_eq!(alice.path(), "~alice/repo");
    for other in [scp, normalize_remote("bob@host.example:~/repo").unwrap(), normalize_remote("ssh://bob@host.example/~/repo").unwrap()] {
        assert_ne!(other, alice);
    }
    // The home folder itself can be the repository.
    let home = normalize_remote("host.example:~alice/.git").unwrap();
    for same in ["alice@host.example:~/.git", "alice@host.example:~", "ssh://alice@host.example/~/.git", "ssh://host.example/~alice"] {
        assert_eq!(normalize_remote(same).unwrap(), home, "{same}");
    }
    for other in ["host.example:~", "bob@host.example:~", "host.example:~alice.git"] {
        assert_ne!(normalize_remote(other).unwrap(), home, "{other}");
    }
    assert_ne!(normalize_remote("host.example:~.git").unwrap(), normalize_remote("host.example:~/.git").unwrap());
    // Git sends these paths as `//~/repo` and `//~alice/repo`, which are in no home folder.
    for folder in ["ssh://alice@host.example//~/repo", "ssh://host.example/%2F~alice/repo", "git://host.example//~alice/repo"] {
        assert_eq!(normalize_remote(folder), Err(UrlError::Path), "{folder}");
    }
    // It sends each of these paths as `~alice/repo`.
    for dropped in ["host.example:a~alice/repo", "bob@host.example:~~alice/repo", "[host.example]:.~alice/repo"] {
        assert_eq!(normalize_remote(dropped), Err(UrlError::Path), "{dropped}");
    }
    for kept in ["host.example:/a~alice/repo", "host.example:ab~alice/repo", "host.example:\u{e9}~alice/repo"] {
        assert!(!normalize_remote(kept).unwrap().path().starts_with('~'), "{kept}");
    }
    // An HTTP user name is never kept.
    assert_eq!(normalize_remote("https://alice@host.example/~/repo").unwrap().path(), "~/repo");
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
fn ssh_and_git_urls_decode_the_host_and_not_the_port() {
    for scheme in ["ssh", "git+ssh", "ssh+git", "git"] {
        let plain = normalize_remote(&format!("{scheme}://host.example/team/app")).unwrap();
        assert_eq!(normalize_remote(&format!("{scheme}://H%4fST.ex%61mple/team/app")).unwrap(), plain);
        for port in ["%32%32", "%32%32%32%32", "%39%34%31%38"] {
            let url = format!("{scheme}://host.example:{port}/team/app");
            assert_eq!(normalize_remote(&url), Err(UrlError::Port), "{url}");
        }
        let address = format!("{scheme}://[2001:db8::%31]/team/app");
        assert_eq!(normalize_remote(&address), Err(UrlError::Host), "{address}");
    }
}

#[test]
fn ssh_user_names_hold_letters_digits_and_a_few_signs() {
    let plain = normalize_remote("ssh://host.example/team/app").unwrap();
    for user in ["git", "_git", "g%69t", "org-123", "a.b+c~d_e"] {
        assert_eq!(normalize_remote(&format!("ssh://{user}@host.example/team/app")).unwrap(), plain, "{user}");
    }
    for user in ["org-123", "a.b+c~d_e"] {
        assert_eq!(normalize_remote(&format!("{user}@host.example:team/app")).unwrap(), plain, "{user}");
    }
    for user in [
        "", "-git", "%2Dgit", ".git", "~git", "+git", "a:b", "a%3Ab", "a%2Fb", "a%40b", "a%5Bb", "a%252Fb", "%zz", "a%", "a%20b", "a%00", "a;b",
        "%C3%A9",
    ] {
        for scheme in ["ssh", "git+ssh", "ssh+git", "git"] {
            let url = format!("{scheme}://{user}@host.example/team/app");
            assert_eq!(normalize_remote(&url), Err(UrlError::User), "{url}");
        }
        assert!(normalize_remote(&format!("{user}@host.example:team/app")).is_err(), "{user}");
    }
    // The `scp` form does not decode, so an escape is not a letter there.
    assert_eq!(normalize_remote("g%69t@host.example:team/app"), Err(UrlError::User));
    // A `git://` URL has no user name.
    assert_eq!(normalize_remote("git://git@host.example/team/app"), Err(UrlError::User));
}

#[test]
fn http_user_names_and_passwords_hold_userinfo_characters() {
    let plain = normalize_remote("https://host.example/team/app").unwrap();
    for user in ["alice", "alice:p-w", ":token", "a%40b.example:x", "evil%2F", "a;b!$&'()*+,=~._", "%C3%A9"] {
        assert_eq!(normalize_remote(&format!("https://{user}@host.example/team/app")).unwrap(), plain, "{user}");
    }
    for user in ["", "-u", "%2Du", "a%00", "a%0A", "a%7F", "%zz", "a%4", "a@b", "a:p[w]", "a\\b", "\u{e9}"] {
        for scheme in ["http", "https"] {
            let url = format!("{scheme}://{user}@host.example/team/app");
            assert_eq!(normalize_remote(&url), Err(UrlError::User), "{url}");
        }
    }
}

#[test]
fn delimiters_in_a_user_name_are_refused() {
    for user in ["git@[other.example]", "[other.example]", "[2001:db8::2]", "a@b", "a]b", "a[b"] {
        for scheme in ["ssh", "git+ssh", "ssh+git", "git", "http", "https"] {
            let url = format!("{scheme}://{user}@host.example/team/app");
            assert_eq!(normalize_remote(&url), Err(UrlError::User), "{url}");
        }
        for scp in [format!("{user}@host.example:team/app"), format!("[{user}@host.example]:team/app")] {
            assert!(matches!(normalize_remote(&scp), Err(UrlError::Host | UrlError::User)), "{scp}");
        }
    }
    for scp in ["a@[b@host.example]:team/app", "a@[b@host.example:22]:team/app", "a@b@[host.example]:team/app", "[a@[host.example]:team/app"] {
        assert_eq!(normalize_remote(scp), Err(UrlError::Host), "{scp}");
    }
    // A `/` before the first `:` makes a local path, in brackets too.
    assert_eq!(normalize_remote("[u/x@host.example]:team/app"), Err(UrlError::LocalPath));
}

#[test]
fn a_host_or_user_name_that_starts_with_a_dash_is_refused_in_every_form() {
    for dash in ["-", "%2D", "%2d"] {
        for scheme in ["https", "http", "ssh", "git+ssh", "ssh+git", "git"] {
            for host in [format!("{dash}host.example"), format!("{dash}oProxyCommand"), format!("host.{dash}example")] {
                let url = format!("{scheme}://{host}/team/app");
                assert_eq!(normalize_remote(&url), Err(UrlError::Host), "{url}");
            }
            let url = format!("{scheme}://{dash}u@host.example/team/app");
            assert_eq!(normalize_remote(&url), Err(UrlError::User), "{url}");
        }
        for scp in ["{}host.example:app", "git@{}host.example:app", "[{}host.example]:app", "git@[{}host.example:22]:app"] {
            let scp = scp.replace("{}", dash);
            assert_eq!(normalize_remote(&scp), Err(UrlError::Host), "{scp}");
        }
        for scp in ["{}u@host.example:app", "{}u@[host.example:22]:app", "[{}u@host.example:22]:app"] {
            let scp = scp.replace("{}", dash);
            assert_eq!(normalize_remote(&scp), Err(UrlError::User), "{scp}");
        }
    }
}

#[test]
fn host_names_keep_the_dns_limits() {
    let label = "a".repeat(63);
    let longest = format!("{label}.{label}.{label}.{}", "a".repeat(61));
    assert_eq!(longest.len(), 253);
    assert_eq!(normalize_remote(&format!("https://{longest}/app")).unwrap().host(), longest);
    assert_eq!(normalize_remote(&format!("https://{longest}./app")).unwrap().host(), longest);
    for host in [format!("{longest}a"), format!("{label}a.example"), "a..example".to_owned(), ".example".to_owned(), "example..".to_owned()] {
        assert_eq!(normalize_remote(&format!("https://{host}/app")), Err(UrlError::Host), "{host}");
    }
    // `git.` skips the DNS search list that `git` can go through.
    assert_eq!(normalize_remote("https://git/app").unwrap().host(), "git");
    assert_eq!(normalize_remote("https://git./app"), Err(UrlError::Host));
    for host in ["192.0.2.1", "host-1.a_b.example", "1.example", "0xg.example", "xn--hst-bma.example"] {
        assert_eq!(normalize_remote(&format!("ssh://{host}/app")).unwrap().host(), host);
    }
    for host in ["1", "0x7f000001", "0X7F.1", "0x", "192.0.2", "192.0.2.256", "192.0.2.01", "192.0.2.0x1", "1.2.3.4.5", "host.1"] {
        assert_eq!(normalize_remote(&format!("ssh://{host}/app")), Err(UrlError::Host), "{host}");
    }
}

#[test]
fn a_bracketed_host_later_in_the_url_is_refused_outside_http() {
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
        "ssh://git@[2001:db8::1]/a@[b]/app",
        "git@[host.example]:a@[b]/app",
        "ssh://host.example/a@[b/app",
        "host.example:a@[b/app",
    ] {
        assert_eq!(normalize_remote(url), Err(UrlError::Path), "{url}");
    }
    // The path of an HTTP URL cannot change the host, and the `scp` form does not decode its path.
    for url in ["https://host.example/a@[b]/app", "http://host.example/a%40%5Bb%5D/app", "host.example:a%40%5Bb%5D/app"] {
        assert_eq!(normalize_remote(url).unwrap().host(), "host.example", "{url}");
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
    assert_eq!(normalize_remote("ssh://host.example:%32%2F2/team/app"), Err(UrlError::Port));
    assert_eq!(normalize_remote("ssh://host.example:%41/team/app"), Err(UrlError::Port));
    assert_eq!(normalize_remote("ssh://host.example:%30/team/app"), Err(UrlError::Port));
    // A `%` that starts no valid escape is refused, and an escape is decoded once.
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
    // Git reads the password of an `scp` text as the start of the path.
    for scp in [
        "alice:hunter2@example.com:team/app",
        "alice:hun/ter2@example.com:/team/app",
        "alice:hunter2@example.com/team/app",
        "alice@mail.example:hunter2@example.com:team/app",
        "alice@mail.example:hun/ter2@example.com:team/app",
    ] {
        assert_eq!(normalize_remote(scp), Err(UrlError::User), "{scp}");
    }
    // In a URL the host ends at the first `/`, so digits before it are a port.
    for url in ["https://alice:12/hunter2@example.com/app", "ssh://alice:12/hunter2@example.com/app", "https://alice:/hunter2@example.com/app"] {
        assert_eq!(normalize_remote(url), Err(UrlError::User), "{url}");
    }
    assert!(normalize_remote("https://example.com/team/app@2").is_ok());
}

#[test]
fn paths_on_this_machine_are_not_remotes() {
    for local in ["/srv/git/app.git", "../app", "./app", "app", r"C:\repos\app", "C:/repos/app", "d:app", "file:///srv/git/app.git", "./a:b"] {
        assert_eq!(normalize_remote(local), Err(UrlError::LocalPath), "{local}");
    }
    for spaced in ["/srv/my repos/app.git", r"C:\Users\Al Ice\app", "C://my repos/app", "file:///srv/my repos/app.git"] {
        assert_eq!(normalize_remote(spaced), Err(UrlError::LocalPath), "{spaced}");
    }
    // A user name before a one-letter host makes it a remote on every platform.
    assert_eq!(normalize_remote("git@x:team/app.git").unwrap(), normalize_remote("ssh://git@x/team/app.git").unwrap());
}

#[test]
fn malformed_remotes_are_refused() {
    for (bad, error) in [
        ("", UrlError::Empty),
        ("   ", UrlError::Empty),
        ("host.example:my app", UrlError::Control),
        ("https://example.com/app\n", UrlError::Control),
        ("ftp://example.com/app", UrlError::UnsupportedScheme("ftp".to_owned())),
        ("Https://example.com/app", UrlError::UnsupportedScheme("Https".to_owned())),
        ("https://example.com", UrlError::MissingPath),
        ("https://example.com/", UrlError::MissingPath),
        ("https:///team/app", UrlError::MissingHost),
        ("ssh://git@/team/app", UrlError::MissingHost),
        ("git@:team/app", UrlError::MissingHost),
        ("https://example.com:0/app", UrlError::Port),
        ("https://example.com:70000/app", UrlError::Port),
        ("https://example.com:12a/app", UrlError::Port),
        ("https://example.com:+22/app", UrlError::Port),
        ("[example.com:0]:app", UrlError::Port),
        ("https://exa mple.com/app", UrlError::Control),
        ("https://example.com/team/../app", UrlError::DotSegment),
        ("https://example.com/team/app?x=1", UrlError::QueryOrFragment),
        ("https://ex%2Fmple.com/app", UrlError::Host),
        ("[2001:db8::1:app", UrlError::Host),
        ("https://[2001:db8::1]x/app", UrlError::Host),
        ("host:", UrlError::MissingPath),
        ("host:.git", UrlError::MissingPath),
        ("host:-app", UrlError::Path),
        ("host::app", UrlError::Path),
        (r"host:team\app", UrlError::Path),
        ("host:a/b://c", UrlError::Path),
    ] {
        assert_eq!(normalize_remote(bad), Err(error), "{bad:?}");
    }
    assert_eq!(normalize_remote(&format!("https://example.com/{}", "a".repeat(5000))), Err(UrlError::TooLong));
}
