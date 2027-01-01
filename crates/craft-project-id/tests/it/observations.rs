//! The host and port Git connected to for a URL, and what `normalize_remote` makes of the same URL.
//!
//! Each row was recorded by running git 2.43.0 with OpenSSH 9.6p1 on Ubuntu 24.04 and git 2.55.0 with
//! OpenSSH 10.5p1 on Windows 11, with a local proxy for HTTP and HTTPS, a proxy command for `git://`
//! and `ssh -G` for the SSH forms.

use craft_project_id::{UrlError, normalize_remote};

use crate::git_host::{connects_to, default_port};

/// What both Git versions did.
enum Seen {
    /// Both connected to this host and port, as they wrote them.
    To(&'static str, u16),
    /// Both refused the URL, or the SSH client did, or it is a local path or a remote helper.
    Refused,
    /// The two did different things.
    Differs,
}

use Seen::{Differs, Refused, To};

/// The URL, what Git did, and the error of `normalize_remote`, or `None` when it gives the host.
type Row = (&'static str, Seen, Option<UrlError>);

/// Runs `normalize_remote` and the model on each row.
#[track_caller]
fn check(rows: impl IntoIterator<Item = Row>) {
    for (url, seen, refused) in rows {
        let recorded = match seen {
            To(host, port) => Some((canonical(host), port)),
            Refused | Differs => None,
        };
        let named = normalize_remote(url).map(|remote| (remote.host().to_owned(), remote.port().unwrap_or(default_port(url))));
        match refused {
            Some(error) => assert_eq!(named, Err(error), "{url}"),
            None => {
                assert!(named.is_ok(), "{url}: {named:?}");
                assert_eq!(named.ok(), recorded, "{url}");
                assert_eq!(connects_to(url), recorded, "the model for {url}");
            }
        }
        // The model may leave a URL open, and never names a host that Git did not connect to.
        if let Some(host) = connects_to(url) {
            assert_eq!(Some(host), recorded, "the model for {url}");
        }
    }
}

/// A recorded host in lowercase, without a last dot, and with an IPv6 address in brackets.
fn canonical(host: &str) -> String {
    let host = host.to_ascii_lowercase();
    match host.trim_matches(['[', ']']).parse::<std::net::Ipv6Addr>() {
        Ok(address) => format!("[{address}]"),
        Err(_) => host.trim_end_matches('.').to_owned(),
    }
}

/// <https://git-scm.com/docs/git-clone#_git_urls> and <https://www.rfc-editor.org/rfc/rfc3986#section-3.2.2>
#[test]
fn plain_hosts_match_what_git_connects_to() {
    check([
        // The documented forms.
        ("https://host.example/app.git", To("host.example", 443), None),
        ("http://host.example/app.git", To("host.example", 80), None),
        ("ssh://host.example/app.git", To("host.example", 22), None),
        ("git+ssh://host.example/app.git", To("host.example", 22), None),
        ("ssh+git://host.example/app.git", To("host.example", 22), None),
        ("git://host.example/app.git", To("host.example", 9418), None),
        ("host.example:app.git", To("host.example", 22), None),
        // Letter case does not matter in a host.
        ("https://HOST.Example/app.git", To("HOST.Example", 443), None),
        ("ssh://HOST.Example/app.git", To("host.example", 22), None),
        // A dot may end a full name.
        ("https://host.example./app.git", To("host.example.", 443), None),
        ("ssh://host.example./app.git", To("host.example.", 22), None),
        // An IPv6 address stands in brackets.
        ("https://[2001:db8::1]:2222/app.git", To("[2001:db8::1]", 2222), None),
        ("git://[2001:db8::1]:2222/app.git", To("2001:db8::1", 2222), None),
        ("[2001:db8::1]:app", To("2001:db8::1", 22), None),
        // HTTP refuses an address without brackets, SSH connects to it, and the scp form ends the host at the `:`.
        ("https://2001:db8::1/app.git", Refused, Some(UrlError::Host)),
        ("ssh://2001:db8::1/app.git", To("2001:db8::1", 22), Some(UrlError::Host)),
        ("2001:db8::1:app", To("0.0.7.209", 22), Some(UrlError::Host)),
        // HTTP leaves the zone out and SSH keeps it.
        ("https://[2001:db8::1%25eth0]/app.git", To("[2001:db8::1]", 443), Some(UrlError::Host)),
        // The other spellings of an IPv4 address: https://curl.se/docs/url-syntax.html
        ("https://3221225985/app.git", To("192.0.2.1", 443), Some(UrlError::Host)),
        ("git://3221225985/app.git", To("3221225985", 9418), Some(UrlError::Host)),
        ("https://192.0.2.010/app.git", To("192.0.2.8", 443), Some(UrlError::Host)),
        ("https://192.0.2.1./app.git", Differs, Some(UrlError::Host)),
        ("https://1.2.3.4.5/app.git", To("1.2.3.4.5", 443), Some(UrlError::Host)),
        // The HTTP clients of the two versions convert a name outside ASCII to different names.
        ("https://h\u{e9}st.example/app.git", Differs, Some(UrlError::Host)),
        ("ssh://h\u{e9}st.example/app.git", To("h\u{e9}st.example", 22), Some(UrlError::Host)),
        // The SSH client refuses punctuation in a host.
        ("ssh://host;x.example/app.git", Refused, Some(UrlError::Host)),
        // Without a name, HTTPS connects to the first name of the path, and SSH to an empty host.
        ("https:///app", To("app", 443), Some(UrlError::MissingHost)),
        ("ssh:///app", To("", 22), Some(UrlError::MissingHost)),
        (":app", To("", 22), Some(UrlError::MissingHost)),
    ]);
}

/// Git refuses a host that starts with a dash, since the SSH client would read it as an option
/// (release notes of Git 2.7.6, in the installed documentation).
#[test]
fn a_dash_at_the_start_of_a_host_or_user_name_is_refused() {
    check([
        // Git refuses the host in the SSH forms and the scp form, and HTTPS connects to it.
        ("ssh://-host.example/app.git", Refused, Some(UrlError::Host)),
        ("git://-host.example/app.git", Refused, Some(UrlError::Host)),
        ("-host.example:app.git", Refused, Some(UrlError::Host)),
        ("https://-host.example/app.git", To("-host.example", 443), Some(UrlError::Host)),
        // An escaped dash is a dash.
        ("ssh://%2Dhost.example/app.git", Refused, Some(UrlError::Host)),
        // After a user name, the SSH client refuses the host.
        ("ssh://user@-host.example/app.git", Refused, Some(UrlError::Host)),
        // Git refuses the user name for SSH, and HTTPS sends it.
        ("ssh://-u@host.example/app.git", Refused, Some(UrlError::User)),
        ("https://-u@host.example/app.git", To("host.example", 443), Some(UrlError::User)),
        ("https://%2Du@host.example/app.git", To("host.example", 443), Some(UrlError::User)),
        // Git refuses a path that starts with a dash in the scp form.
        ("host.example:-app", Refused, Some(UrlError::Path)),
    ]);
}

/// <https://www.rfc-editor.org/rfc/rfc3986#section-3.2.1>
#[test]
fn user_names_match_what_git_connects_to() {
    check([
        // An HTTP URL may hold any password, and the name before it may be empty.
        ("https://:pw@host.example/app.git", To("host.example", 443), None),
        ("https://user%2Fx@host.example/app.git", To("host.example", 443), None),
        // SSH decodes the URL before it looks for the `/`.
        ("ssh://user%2Fx@host.example/app.git", To("user", 22), Some(UrlError::User)),
        // HTTP refuses two `@`, and SSH takes the host after the last one: https://man.openbsd.org/ssh
        ("https://a@b@host.example/app.git", Refused, Some(UrlError::User)),
        ("ssh://a@b@host.example/app.git", To("host.example", 22), Some(UrlError::User)),
        // The SSH client gets an empty user name and stops.
        ("ssh://@host.example/app.git", Refused, Some(UrlError::User)),
        // An escaped control character is refused by HTTP.
        ("https://user%00@host.example/app.git", Refused, Some(UrlError::User)),
        // The SSH clients differ on a `\`.
        ("ssh://user%5Cx@host.example/app.git", Differs, Some(UrlError::User)),
        ("https://a.example\\@b.example/app.git", To("b.example", 443), Some(UrlError::User)),
        // The scp form does not decode a user name.
        ("user%5B@host.example:app.git", To("host.example", 22), Some(UrlError::User)),
        // With a password in an SSH URL, the port stays in the host name.
        ("ssh://user:pw@host.example:2222/app.git", To("host.example:2222", 22), Some(UrlError::User)),
        ("ssh://user:pw@host.example/app.git", To("host.example", 22), Some(UrlError::User)),
        // The scp form has no password: the host ends at the first `:`.
        ("user:pw@host.example:app", To("user", 22), Some(UrlError::User)),
        ("user:p/w@host.example/app", To("user", 22), Some(UrlError::User)),
        ("git@host.example:a@b.example:c", To("host.example", 22), Some(UrlError::User)),
        // The `git` scheme has no user name, and Git looks the whole text up.
        ("git://user@host.example/app.git", To("user@host.example", 9418), Some(UrlError::User)),
    ]);
}

/// <https://www.rfc-editor.org/rfc/rfc3986#section-2.1>
#[test]
fn escaped_hosts_match_what_git_connects_to() {
    check([
        // Every URL form decodes an escaped letter, and the scp form does not.
        ("https://h%6Fst.example/app.git", To("host.example", 443), None),
        ("ssh://h%6Fst.example/app.git", To("host.example", 22), None),
        ("git://h%6Fst.example/app.git", To("host.example", 9418), None),
        ("h%6Fst.example:app.git", To("h%6Fst.example", 22), Some(UrlError::Host)),
        // An escaped `/`, `@` or `:` splits an SSH URL, and HTTPS refuses it.
        ("https://host%2Fx.example/app.git", Refused, Some(UrlError::Host)),
        ("ssh://host%2Fx.example/app.git", To("host", 22), Some(UrlError::Host)),
        ("ssh://host%40b.example/app.git", To("b.example", 22), Some(UrlError::Host)),
        ("https://host.example%3A2222/app.git", Refused, Some(UrlError::Host)),
        ("ssh://host.example%3A2222/app.git", To("host.example", 2222), Some(UrlError::Host)),
        // SSH keeps `%00` and a broken escape as text, and decodes once.
        ("https://host%00.example/app.git", Refused, Some(UrlError::Host)),
        ("ssh://host%00.example/app.git", To("host%00.example", 22), Some(UrlError::Host)),
        ("ssh://host%zz.example/app.git", To("host%zz.example", 22), Some(UrlError::Host)),
        ("ssh://host%256F.example/app.git", To("host%6F.example", 22), Some(UrlError::Host)),
    ]);
}

/// <https://www.rfc-editor.org/rfc/rfc3986#section-3.2.3>
#[test]
fn ports_match_what_git_connects_to() {
    check([
        // An empty port is the default.
        ("https://host.example:/app.git", To("host.example", 443), None),
        ("git://host.example:/app.git", To("host.example", 9418), None),
        // Leading zeros do not count.
        ("https://host.example:022/app.git", To("host.example", 22), None),
        ("ssh://host.example:022/app.git", To("host.example", 22), None),
        ("https://host.example:0000000022/app.git", To("host.example", 22), None),
        // The SSH client refuses port 0.
        ("ssh://host.example:0/app.git", Refused, Some(UrlError::Port)),
        // HTTPS refuses a port over 65535, and SSH makes it a part of the host name.
        ("https://host.example:65536/app.git", Refused, Some(UrlError::Port)),
        ("ssh://host.example:65536/app.git", To("host.example:65536", 22), Some(UrlError::Port)),
        // Only SSH reads a `+` and escaped digits.
        ("ssh://host.example:+22/app.git", To("host.example", 22), Some(UrlError::Port)),
        ("https://host.example:%32%32%32%32/app.git", Refused, Some(UrlError::Port)),
        ("ssh://host.example:%32%32%32%32/app.git", To("host.example", 2222), Some(UrlError::Port)),
        // After an address, SSH drops a port that is no number, and any text before the `:`.
        ("ssh://[2001:db8::1]:abc/app.git", To("2001:db8::1", 22), Some(UrlError::Port)),
        ("ssh://[2001:db8::1]2222/app.git", To("2001:db8::1", 22), Some(UrlError::Host)),
        // The scp form has no port outside brackets.
        ("host.example:22:app", To("host.example", 22), None),
    ]);
}

/// Brackets around a name are not in the documentation or RFC 3986.
#[test]
fn bracketed_names_match_what_git_connects_to() {
    check([
        // The scp form gives a port in brackets, with the user name before or in them.
        ("[host.example:2222]:/app", To("host.example", 2222), None),
        ("user@[host.example:2222]:app", To("host.example", 2222), None),
        ("[user@host.example:2222]:app", To("host.example", 2222), None),
        ("[host.example]:app", To("host.example", 22), None),
        ("[git@2001:db8::1]:app", To("2001:db8::1", 22), None),
        // An empty port in brackets stays in the host name.
        ("[host.example:]:app", To("host.example:", 22), Some(UrlError::Port)),
        // Text after the `]` is dropped, and an inner bracket is kept.
        ("[host.example]x:app.git", To("host.example", 22), Some(UrlError::Host)),
        ("[[2001:db8::1]:2222]:app", To("[2001:db8::1", 22), Some(UrlError::Host)),
        // HTTPS refuses a bracketed name, SSH removes the brackets, and the `git` scheme keeps the port as text.
        ("https://[host.example]/app.git", Refused, Some(UrlError::Host)),
        ("ssh://[host.example]/app.git", To("host.example", 22), Some(UrlError::Host)),
        ("ssh://[host.example:2222]/app.git", To("host.example", 2222), Some(UrlError::Host)),
        ("git://[host.example:2222]/app.git", To("host.example:2222", 9418), Some(UrlError::Host)),
        // A bracket at the start of the user name gives SSH the host, and HTTPS connects to the host after the `@`.
        ("ssh://[b.example]@host.example/app.git", To("b.example", 22), Some(UrlError::User)),
        ("https://[b.example]@host.example/app.git", To("host.example", 443), Some(UrlError::User)),
    ]);
}

/// <https://www.rfc-editor.org/rfc/rfc3986#section-3.2>
#[test]
fn text_after_the_host_matches_what_git_connects_to() {
    check([
        // HTTPS ends the host at a `?`, and SSH only at a `/`.
        ("https://a.example?x@b.example/app", To("a.example", 443), Some(UrlError::QueryOrFragment)),
        ("ssh://a.example?x@b.example/app", To("b.example", 22), Some(UrlError::QueryOrFragment)),
        // SSH refuses a URL without a `/`.
        ("ssh://host.example", Refused, Some(UrlError::MissingPath)),
        // A bracketed text after an `@` in the path is the host for SSH and a part of it for the `git` scheme.
        ("https://host.example/a@[b.example]/app", To("host.example", 443), None),
        ("ssh://host.example/a@[b.example]:33/app", To("b.example", 33), Some(UrlError::Path)),
        ("ssh://[2001:db8::1]/a@[b.example]/app", To("b.example", 22), Some(UrlError::Path)),
        ("ssh://user@[2001:db8::1]/a@[b.example]/app", To("2001:db8::1", 22), Some(UrlError::Path)),
        ("git://host.example/a@[b.example]/app", To("host.example/a@b.example", 9418), Some(UrlError::Path)),
        ("host.example:a@[b.example]:x", To("b.example", 22), Some(UrlError::Path)),
        ("[host.example]:a@[b.example]:x", To("b.example", 22), Some(UrlError::Path)),
        ("user@[host.example]:a@[b.example]:x", To("host.example", 22), Some(UrlError::Path)),
        // The same with escapes, which the scp form does not decode.
        ("ssh://host.example/a%40%5Bb.example%5D/app", To("b.example", 22), Some(UrlError::Path)),
        ("host.example:a%40%5Bb.example%5D:x", To("host.example", 22), None),
        // Without a `]` it is a path. It is refused all the same.
        ("ssh://host.example/a@[b.example/app", To("host.example", 22), Some(UrlError::Path)),
        // A `\` in the path of a URL does not change the host.
        ("https://host.example/a\\b", To("host.example", 443), None),
        ("ssh://host.example/a\\b", To("host.example", 22), None),
        // An escaped space is accepted in the path. SSH refuses it in the host.
        ("https://host.example/my%20repo/app", To("host.example", 443), None),
        ("ssh://host.example/my%20repo/app", To("host.example", 22), None),
        ("git://host.example/my%20repo/app", To("host.example", 9418), None),
        ("ssh://ho%20st.example/app", Refused, Some(UrlError::Host)),
        // An `@`, a `:` or a bracketed text alone in the path does not change the host.
        ("ssh://host.example/x@b.example:33/app", To("host.example", 22), None),
        ("ssh://host.example/[b.example]:33/app", To("host.example", 22), None),
        ("ssh://[2001:db8::1]/a]:33/app", To("2001:db8::1", 22), None),
    ]);
}

/// <https://git-scm.com/docs/git-clone#_git_urls>
#[test]
fn the_form_of_a_remote_matches_what_git_reads() {
    check([
        // A `/` before the first `:` makes a local path, in brackets too.
        ("/host.example:app", Refused, Some(UrlError::LocalPath)),
        ("[a.example/b]:app", Refused, Some(UrlError::LocalPath)),
        // One character before the `:` is a drive on Windows and a host on Linux.
        ("C:app", Differs, Some(UrlError::LocalPath)),
        ("\u{e9}:app", Differs, Some(UrlError::LocalPath)),
        // With a user name or in brackets, it is a host on both.
        ("u@C:app", To("c", 22), None),
        ("[C]:app", To("c", 22), None),
        // The bracket of an address is not a drive.
        ("[::1]:app.git", To("::1", 22), None),
        // `name::rest` names a remote helper, and a user name before it makes it the scp form.
        ("host.example::app", Refused, Some(UrlError::Path)),
        ("user@host.example::app", To("host.example", 22), Some(UrlError::Path)),
        // Git reads the text before a `://` as a protocol.
        ("user@host.example:https://b.example/app", Refused, Some(UrlError::Path)),
        // Windows separators after the scheme leave the scp form.
        ("https:\\\\host.example\\app", To("https", 22), Some(UrlError::Path)),
        // Git asks for a helper for a scheme in capitals. Windows finds one for HTTPS.
        ("SSH://host.example/app", Refused, Some(UrlError::UnsupportedScheme("SSH".to_owned()))),
        ("HTTPS://host.example/app", Differs, Some(UrlError::UnsupportedScheme("HTTPS".to_owned()))),
        // White space around the URL is a part of it. Only SSH accepts a line end after the path.
        (" https://host.example/app", Refused, Some(UrlError::Control)),
        ("https://host.example/app\n", Refused, Some(UrlError::Control)),
        ("ssh://host.example/app\n", To("host.example", 22), Some(UrlError::Control)),
    ]);
}
