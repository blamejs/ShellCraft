#![no_main]

use craft_layered_file::{Hunk, diff3, merge};
use libfuzzer_sys::fuzz_target;

// The input is three texts separated by NUL bytes. The hunks of their three-way diff give back
// each text, and a merge where one side is the ancestor is the other side.
fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let mut parts = text.splitn(3, '\0');
    let (a, m, t) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let Ok(hunks) = diff3(a, m, t) else { return };
    let (mut ra, mut rm, mut rt) = (String::new(), String::new(), String::new());
    for h in hunks {
        let (x, y, z) = match h {
            Hunk::Same(s) => (s, s, s),
            Hunk::Mine { ancestor, mine } => (ancestor, mine, ancestor),
            Hunk::Theirs { ancestor, theirs } => (ancestor, ancestor, theirs),
            Hunk::Both { ancestor, text } => (ancestor, text, text),
            Hunk::Conflict { ancestor, mine, theirs } => (ancestor, mine, theirs),
            _ => return,
        };
        ra.push_str(x);
        rm.push_str(y);
        rt.push_str(z);
    }
    assert!(ra == a && rm == m && rt == t);
    if let Ok(merged) = merge(a, a, t) {
        assert!(merged.conflicts == 0 && merged.text == t);
    }
});
