//! A form's bytes around its file: escaped names, refused boundaries and media types, and the
//! body length.

use craft_chat::form::MAX_BOUNDARY;
use craft_chat::{CallError, Form};

fn form() -> Form {
    Form::new("file", "notes.pdf", Some("application/pdf".into()), 3).field("purpose", "tests")
}

#[test]
fn the_fields_come_first_and_the_file_part_last() {
    let framed = form().frame("b0und").unwrap();
    let head = String::from_utf8(framed.head.clone()).unwrap();
    let field = head.find("name=\"purpose\"\r\n\r\ntests\r\n").unwrap();
    let file = head.find("name=\"file\"; filename=\"notes.pdf\"\r\nContent-Type: application/pdf\r\n\r\n").unwrap();
    assert!(head.starts_with("--b0und\r\n") && field < file, "{head}");
    assert!(head.ends_with("\r\n\r\n"), "the file's bytes do not start right after the part's headers");
    assert_eq!(framed.tail, b"\r\n--b0und--\r\n");
    assert_eq!(framed.body_len(3), Some(u64::try_from(framed.head.len() + framed.tail.len() + 3).unwrap()));
    assert_eq!(framed.body_len(u64::MAX), None, "a length that overflows is reported");
}

#[test]
fn quotes_and_line_breaks_in_names_cannot_add_headers() {
    let form = Form::new("fi\"le", "a\"b\r\nContent-Type: text/html\r\n.pdf", None, 0).field("x\r\ny", "1");
    let head = String::from_utf8(form.frame("b0und").unwrap().head).unwrap();
    assert!(head.contains("filename=\"a%22b%0D%0AContent-Type: text/html%0D%0A.pdf\""), "{head}");
    assert!(head.contains("name=\"fi%22le\"") && head.contains("name=\"x%0D%0Ay\""), "{head}");
    assert!(!head.contains("\r\nContent-Type"), "a name added a header: {head}");
}

#[test]
fn a_media_type_with_a_line_break_is_refused() {
    let form = Form::new("file", "a.txt", Some("text/plain\r\nX-Other: 1".into()), 0);
    assert!(matches!(form.frame("b0und"), Err(CallError::Invalid { status: None, .. })));
}

#[test]
fn a_boundary_must_be_one_rfc_2046_allows_and_absent_from_the_fields() {
    let longest = "b".repeat(MAX_BOUNDARY);
    assert!(form().frame(&longest).is_ok());
    assert!(form().frame("a:b?c").is_ok());
    assert_eq!(Form::content_type("a:b?c"), "multipart/form-data; boundary=\"a:b?c\"", "a boundary with `:` is not quoted");
    for boundary in [String::new(), "b".repeat(MAX_BOUNDARY + 1), "has space".into(), "quo\"te".into(), "line\r\n".into()] {
        assert!(form().frame(&boundary).is_err(), "the boundary {boundary:?} is accepted");
    }
    let clash = Form::new("file", "a.txt", None, 0).field("note", "text --b0und more");
    assert!(clash.frame("b0und").is_err(), "a field that holds the boundary is sent");
    let named = Form::new("file", "--b0und.txt", None, 0);
    assert!(named.frame("b0und").is_err(), "a file name that holds the boundary is sent");
}
