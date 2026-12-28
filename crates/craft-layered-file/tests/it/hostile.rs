//! Every parser in the crate, run on damaged copies of valid input.

use craft_layered_file::{CommentSyntax, ContentHash, DeviceId, LocalEdit, MarkerLine, Markers, Scope, diff3, local_edit, merge, read_file};
use craft_testkit::hostile::{HammerConfig, hammer};

const FILE: &str = "# Rules\nbase line\n<!-- app:v1 machine dev-1 begin -->\nsection\n<!-- app:v1 machine dev-1 end -->\ntail\n";

#[test]
fn managed_files() {
    for (seed, syntax) in [(FILE.to_owned(), CommentSyntax::Html), (FILE.replace("<!-- ", "# ").replace(" -->", ""), CommentSyntax::Hash)] {
        hammer(&HammerConfig::new("managed file", 2_000), seed.as_bytes(), move |data| {
            let (Ok(markers), Ok(device)) = (Markers::new("app", syntax), DeviceId::parse("dev-1")) else { return };
            let text = String::from_utf8_lossy(data);
            for scope in [Scope::SharedBase, Scope::Synced] {
                if let Ok(parts) = read_file(scope, &text, &device, &markers) {
                    // Every part of a file that reads is free of markers.
                    assert!(markers.check_text(&parts.before).is_ok() && markers.check_text(&parts.after).is_ok());
                    assert!(parts.section.as_deref().is_none_or(|s| markers.check_text(s).is_ok()));
                }
                if let Ok(LocalEdit::Section(s)) = local_edit(scope, "# Rules\nbase line\n", "section\n", &text, &device, &markers) {
                    assert!(markers.check_text(&s).is_ok());
                }
            }
        });
    }
}

#[test]
fn three_way_merges() {
    hammer(&HammerConfig::new("three-way merge", 1_000), b"a\nb\nc\n\x00a\nB\nc\nd\n\x00x\na\nb\nC\n", |data| {
        let text = String::from_utf8_lossy(data);
        let mut parts = text.splitn(3, '\0');
        let (a, m, t) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let hunks = diff3(a, m, t).unwrap();
        assert_eq!(crate::diff3::ancestor(&hunks), a);
        assert_eq!(crate::diff3::side(&hunks, true), m);
        assert_eq!(crate::diff3::side(&hunks, false), t);
        let merged = merge(a, m, t).unwrap();
        if merged.conflicts == 0 && m == a {
            assert_eq!(merged.text, t);
        }
    });
}

#[test]
fn ids_tags_and_hashes() {
    hammer(&HammerConfig::new("marker tag", 1_000), b"app-2", |data| {
        let tag = String::from_utf8_lossy(data);
        for syntax in [CommentSyntax::Html, CommentSyntax::Hash] {
            let (Ok(markers), Ok(device)) = (Markers::new(&tag, syntax), DeviceId::parse("dev-1")) else { continue };
            // A tag that is accepted gives markers that read back.
            assert_eq!(markers.classify(&markers.begin(&device)), Some(MarkerLine::Begin(device.clone())));
            assert_eq!(markers.classify(&markers.end(&device)), Some(MarkerLine::End(device)));
        }
    });
    hammer(&HammerConfig::new("device id", 1_000), b"dev-01_A", |data| {
        if let Ok(id) = DeviceId::parse(&String::from_utf8_lossy(data)) {
            assert_eq!(DeviceId::parse(id.as_str()).ok(), Some(id));
        }
    });
    // The seed is a literal, which does not depend on how a hash is written.
    let seed = "0123456789abcdef".repeat(4);
    hammer(&HammerConfig::new("content hash", 1_000), seed.as_bytes(), |data| {
        if let Ok(h) = ContentHash::parse_hex(&String::from_utf8_lossy(data)) {
            assert_eq!(ContentHash::parse_hex(&h.to_string()).ok(), Some(h));
        }
    });
}
