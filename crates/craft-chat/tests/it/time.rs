//! HTTP dates read as server times.

use craft_chat::ServerTime;
use craft_chat::time::MAX_HTTP_DATE;

/// 2 December 2026, 10:00:00 UTC.
const AT: ServerTime = ServerTime::from_unix_millis(1_796_205_600_000);

#[test]
fn the_two_obsolete_http_forms_are_read() {
    for text in ["Wednesday, 02-Dec-26 10:00:00 GMT", "wednesday, 02-dec-26 10:00:00 gmt", "Wed Dec  2 10:00:00 2026", "Wed Dec 02 10:00:00 2026"] {
        assert_eq!(ServerTime::from_http_date(text), Some(AT), "{text:?}");
    }
    let old = ServerTime::from_http_date("Sun, 06 Nov 1994 08:49:37 GMT");
    assert!(old.is_some());
    assert_eq!(ServerTime::from_http_date("Sunday, 06-Nov-94 08:49:37 GMT"), old);
    for bad in [
        "Thursday, 02-Dec-26 10:00:00 GMT",
        "Wed, 02-Dec-26 10:00:00 GMT",
        "Wednesday 02-Dec-26 10:00:00 GMT",
        "Wednesday, 02-Dec-26 10:00:00 EST",
        "Wednesday, 02-Dec-126 10:00:00 GMT",
        "Wednesday, 02-Dec-26-1 10:00:00 GMT",
        "Wednesday, 31-Feb-26 10:00:00 GMT",
        "Thu Dec  2 10:00:00 2026",
        "Wed Feb 31 10:00:00 2026",
        "Wed Dec  2 10:00:00 2026 GMT",
        "Wed Dec  2 10:00 2026",
        "Wed Dec  2 10:00:00 26",
    ] {
        assert_eq!(ServerTime::from_http_date(bad), None, "{bad:?}");
    }
}

#[test]
fn comments_are_left_out_wherever_they_stand() {
    for text in [
        "Wed, 02 Dec 2026 10:00:00 GMT (one) (two)",
        "Wed, 02 Dec 2026 10:00:00 GMT(UTC)",
        "Wed, 02 Dec 2026 05:00:00 EST(a)(b)",
        "Wed, 02 Dec 2026 10:00:00 +0000(UTC)",
        "(a) Wed (b), 02 (c) Dec(d)2026 10(e):00:00 GMT",
        r"Wed, 02 Dec 2026 10:00:00 GMT (a (b \) c) \\)",
        "Wed, 02 Dec 2026 10:00:00 GMT (caf\u{e9})",
    ] {
        assert_eq!(ServerTime::from_http_date(text), Some(AT), "{text:?}");
    }
    for bad in [
        "Wed, 02 Dec 2026 10:00:00 GMT (a",
        "Wed, 02 Dec 2026 10:00:00 GMT a)",
        "Wed, 02 Dec 2026 10:00:00 GMT (a (b)",
        r"Wed, 02 Dec 2026 10:00:00 GMT (a\)",
        r"Wed, 02 Dec 2026 10:00:00 GMT (a) \",
        "Wed, 02 Dec 2026 10:00:00 GMT (a) b",
        "Wed, 02 Dec 2026 1(a)0:00:00 GMT",
        "Wed, 02 Dec 2026 10:00:00 (GMT)",
        "Wed, 02 Dec 2026 10:00:00 CEST(GMT)",
        "(Wed, 02 Dec 2026 10:00:00 GMT)",
    ] {
        assert_eq!(ServerTime::from_http_date(bad), None, "{bad:?}");
    }
}

#[test]
fn a_date_past_the_length_limit_is_not_read() {
    let nested = |depth: usize| format!("Wed, 02 Dec 2026 10:00:00 GMT {}{}", "(".repeat(depth), ")".repeat(depth));
    let deepest = (MAX_HTTP_DATE - nested(0).len()) / 2;
    assert_eq!(ServerTime::from_http_date(&nested(deepest)), Some(AT));
    assert_eq!(ServerTime::from_http_date(&nested(deepest + 1)), None);
}
