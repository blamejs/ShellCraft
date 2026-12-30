use craft_layered_file::{CommentSyntax, DeviceId, DeviceIdError, MarkerLine, Markers, TagError};

use crate::{device, hash, md};

#[test]
fn markers_read_back_as_the_device_they_name() {
    for markers in [md(), hash()] {
        let id = device("d-01_AB");
        assert_eq!(markers.classify(&markers.begin(&id)), Some(MarkerLine::Begin(id.clone())));
        assert_eq!(markers.classify(&format!("{} \t\r\n", markers.end(&id))), Some(MarkerLine::End(id.clone())));
        assert_eq!(markers.classify("ordinary text"), None);
    }
}

#[test]
fn an_indented_line_is_a_marker_only_where_it_is_a_comment() {
    let (m, h, id) = (md(), hash(), device("d1"));
    for indent in ["  ", "\t", "\u{feff} "] {
        assert_eq!(m.classify(&format!("{indent}{}", m.begin(&id))), Some(MarkerLine::Begin(id.clone())), "{indent:?}");
        for line in [h.begin(&id), h.end(&id), "# app:v2 machine d1 begin".to_owned(), "## app: x".to_owned()] {
            assert!(h.classify(&line).is_some(), "{line}");
            assert_eq!(h.classify(&format!("{indent}{line}")), None, "{indent:?} {line}");
        }
    }
}

#[test]
fn every_line_in_the_marker_shape_counts_as_a_marker() {
    let m = md();
    for line in ["<!-- APP:v1 machine d begin -->", "<!--app :v1 machine d begin-->", "<!-- app:v1 machine d middle -->", "<!-- app: -->"] {
        assert_eq!(m.classify(line), Some(MarkerLine::Unreadable), "{line}");
    }
    assert_eq!(m.classify("<!-- app:v2 machine d begin -->"), Some(MarkerLine::UnknownVersion));
    let h = hash();
    assert_eq!(h.classify("## app:v1 machine d begin"), Some(MarkerLine::Unreadable));
    assert_eq!(h.classify("#app:v9"), Some(MarkerLine::UnknownVersion));
    // A comment that only starts with the tag's letters is ordinary text.
    assert_eq!(m.classify("<!-- apple: red -->"), None);
    assert_eq!(h.classify("# app is installed"), None);
    // Each syntax reads its own comments only.
    assert_eq!(m.classify("# app:v1 machine d begin"), None);
    assert_eq!(h.classify("<!-- app:v1 machine d begin -->"), None);
}

#[test]
fn text_with_a_marker_shaped_line_is_refused_with_the_line() {
    let m = md();
    let err = m.check_text("one\ntwo\n  <!-- app:v1 machine x end -->\nfour").unwrap_err();
    assert_eq!(err.line, 3);
    assert!(err.text.contains("machine x end"));
    assert!(m.check_text("one\n<!-- a comment -->\n").is_ok());
}

#[test]
fn a_marker_with_a_colon_past_the_scan_window_is_still_refused() {
    let markers = hash();
    let comments = "# ordinary comment\r\n".repeat(1000);
    let marker = format!("\u{feff}# app{}:v2 machine d begin", "\u{2003}".repeat(3000));
    let error = markers.check_text(&format!("{comments}{marker}\r\n")).unwrap_err();
    assert_eq!(error.line, 1001);
    assert_eq!(error.text, marker);
}

#[test]
fn tags_and_device_ids_take_only_their_characters() {
    assert_eq!(Markers::new("", CommentSyntax::Html), Err(TagError::Empty));
    assert_eq!(Markers::new("App", CommentSyntax::Html), Err(TagError::Character('A')));
    assert_eq!(Markers::new("1app", CommentSyntax::Html), Err(TagError::Character('1')));
    assert_eq!(Markers::new(&"a".repeat(33), CommentSyntax::Html), Err(TagError::TooLong));
    assert_eq!(DeviceId::parse(""), Err(DeviceIdError::Empty));
    assert_eq!(DeviceId::parse("a b"), Err(DeviceIdError::Character(' ')));
    assert_eq!(DeviceId::parse("a-->"), Err(DeviceIdError::Character('>')));
    assert_eq!(DeviceId::parse(&"a".repeat(65)), Err(DeviceIdError::TooLong));
}
