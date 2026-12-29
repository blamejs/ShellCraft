//! Uploads and deletes: the requests the Files API pages describe, the limits checked before
//! sending, the replies read back, and both through the transport and the scripted server.

use std::sync::Arc;

use craft_chat::http::{Body, Endpoint, HttpTransport, Limits};
use craft_chat::scripted::{Reply, ScriptedServer, StaticCredentials};
use craft_chat::{CallError, CredentialHandle, Fault, FileKind, Method, Part, Response, ServerTime, Token};
use craft_chat_anthropic::files::{self, EXPIRES_IN, FILES_PATH, FORBIDDEN_IN_FILENAME, MAX_FILE_BYTES, MAX_FILENAME, Upload};

use crate::support::{self, DELETED, FILE_GONE, UPLOADED, request, user};

fn upload(filename: &str, len: u64, expires_in: Option<u64>) -> Upload {
    Upload { filename: filename.into(), media_type: Some("application/pdf".into()), len, expires_in }
}

fn reply(status: u16, body: &str) -> Response<'_> {
    Response { status, headers: &[], body: body.as_bytes() }
}

#[test]
fn an_upload_is_a_form_post_with_the_file_part_and_the_expiry() {
    let wire = support::wire();
    let (head, form) = wire.upload_file(&upload("notes.pdf", 3, Some(3_600))).unwrap();
    assert_eq!(head.path, FILES_PATH);
    let header = |name: &str| head.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str());
    assert_eq!(header("anthropic-version"), Some(wire.version()));
    assert_eq!(header("anthropic-beta"), None, "the Files API needs no beta header");
    assert_eq!(form.file_len(), 3);
    let text = String::from_utf8(form.frame("b0und").unwrap().head).unwrap();
    assert!(text.contains("name=\"expires_in_seconds\"\r\n\r\n3600\r\n"), "{text}");
    assert!(text.contains("name=\"file\"; filename=\"notes.pdf\"\r\nContent-Type: application/pdf\r\n"), "{text}");

    let (_, form) = wire.upload_file(&upload("notes.pdf", 3, None)).unwrap();
    assert!(form.fields().is_empty(), "an expiry is sent that the caller did not set");
}

#[test]
fn the_pages_limits_are_checked_before_anything_is_sent() {
    let refused = |upload: Upload| match support::wire().upload_file(&upload) {
        Err(CallError::Invalid { status: None, .. }) => true,
        Ok(_) => false,
        Err(other) => panic!("not an invalid request: {other:?}"),
    };
    assert!(!refused(upload("a.pdf", MAX_FILE_BYTES, None)));
    assert!(refused(upload("a.pdf", MAX_FILE_BYTES + 1, None)), "a file over 500 MB is sent");

    assert!(!refused(upload(&"é".repeat(MAX_FILENAME), 1, None)), "a name of 255 characters in more bytes is refused");
    assert!(refused(upload(&"a".repeat(MAX_FILENAME + 1), 1, None)));
    assert!(refused(upload("", 1, None)));
    for c in FORBIDDEN_IN_FILENAME.into_iter().chain(['\u{0}', '\n', '\u{1f}']) {
        assert!(refused(upload(&format!("a{c}b.pdf"), 1, None)), "the file name a{c:?}b.pdf is sent");
    }

    assert!(!refused(upload("a.pdf", 1, Some(*EXPIRES_IN.start()))) && !refused(upload("a.pdf", 1, Some(*EXPIRES_IN.end()))));
    assert!(refused(upload("a.pdf", 1, Some(EXPIRES_IN.start() - 1))));
    assert!(refused(upload("a.pdf", 1, Some(EXPIRES_IN.end() + 1))));
}

#[test]
fn a_delete_names_its_file_and_no_other_path() {
    let wire = support::wire();
    assert_eq!(wire.delete_file("file_fixtureUpload-02").unwrap().path, format!("{FILES_PATH}/file_fixtureUpload-02"));
    for id in ["..", ".", "a/../b", "x?y=1", "a#b", "a%2Fb", "a b"] {
        let path = wire.delete_file(id).unwrap().path;
        let rest = path.strip_prefix(&format!("{FILES_PATH}/")).unwrap();
        assert!(!rest.is_empty(), "the id {id:?} gives an empty segment in {path}");
        assert!(rest.chars().all(|c| c.is_ascii_alphanumeric() || "_-%".contains(c)), "the id {id:?} gives the path {path}");
    }
    assert!(wire.delete_file("").is_err());
}

#[test]
fn an_uploaded_file_is_named_by_its_id_in_a_message() {
    let uploaded = files::uploaded(&reply(200, UPLOADED)).unwrap();
    assert_eq!(uploaded.kind(), Some(FileKind::Document));
    assert!(uploaded.expires_at.is_some());
    let body = support::body(&request(vec![user(vec![Part::File(uploaded.file_ref().unwrap())])]));
    assert_eq!(body["messages"][0]["content"][0]["type"], "document");
    assert_eq!(body["messages"][0]["content"][0]["source"], serde_json::json!({"type": "file", "file_id": uploaded.id}));

    let image = files::Uploaded { mime_type: "image/png".into(), ..uploaded.clone() };
    assert_eq!(image.kind(), Some(FileKind::Image));
    let other = files::Uploaded { mime_type: "application/zip".into(), ..uploaded };
    assert_eq!(other.file_ref(), None, "a file no message block takes is offered as one");
}

#[test]
fn an_expiry_is_read_as_the_instant_it_names() {
    let expiry = |at: &str| {
        let mut changed: serde_json::Value = serde_json::from_str(UPLOADED).unwrap();
        changed["expires_at"] = at.into();
        files::uploaded(&reply(200, &changed.to_string())).map(|uploaded| uploaded.expires_at)
    };
    // 2026-12-02T11:00:00Z in milliseconds since the Unix epoch.
    let at = 1_796_209_200_000;
    for (text, millis) in [
        ("2026-12-02T11:00:00Z", at),
        ("2026-12-02t11:00:00z", at),
        ("2026-12-02T16:30:00+05:30", at),
        ("2026-12-02T10:59:59.999999999999Z", at - 1),
        ("1969-12-31T23:59:59.9995Z", -1),
    ] {
        assert_eq!(expiry(text), Ok(Some(ServerTime::from_unix_millis(millis))), "{text}");
    }
    for text in ["", "2026-12-02", "2026-12-02T11:00:00", "2026-02-30T11:00:00Z", "2026-12-02T24:00:01Z", "2026-12-02T11:00:00+24:00"] {
        assert_eq!(expiry(text), Err(CallError::Transport(Fault::Malformed)), "{text:?}");
    }
}

#[test]
fn hostile_upload_replies_are_malformed() {
    let mut fixture: serde_json::Value = serde_json::from_str(UPLOADED).unwrap();
    let mut variants = Vec::new();
    for (key, value) in [
        ("id", serde_json::Value::Null),
        ("id", "".into()),
        ("id", "file_\u{7}bell".into()),
        ("type", "file_deleted".into()),
        ("size_bytes", (-1).into()),
        ("expires_at", "next week".into()),
    ] {
        let mut changed = fixture.clone();
        changed[key] = value;
        variants.push(changed.to_string());
    }
    fixture.as_object_mut().unwrap().remove("id");
    variants.push(fixture.to_string());
    variants.push("not json".into());
    for body in variants {
        assert_eq!(files::uploaded(&reply(200, &body)), Err(CallError::Transport(Fault::Malformed)), "{body}");
    }
}

#[test]
fn a_delete_reply_must_name_the_deleted_file() {
    let id = "file_fixtureUpload-02";
    assert_eq!(files::deleted(&reply(200, DELETED), id), Ok(()));
    assert_eq!(files::deleted(&reply(200, &format!(r#"{{"id":"{id}"}}"#)), id), Ok(()), "a reply without the optional type is refused");
    for body in [DELETED.replace("file_deleted", "file"), DELETED.replace(id, "file_other1"), "{}".into()] {
        assert_eq!(files::deleted(&reply(200, &body), id), Err(CallError::Transport(Fault::Malformed)), "{body}");
    }
}

#[test]
fn refused_file_requests_classify_as_calls_do() {
    assert_eq!(files::uploaded(&reply(404, FILE_GONE)), Err(CallError::FileGone { file: "file_fixtureGone-01".into() }));
    assert_eq!(files::deleted(&reply(404, FILE_GONE), "file_fixtureGone-01"), Err(CallError::FileGone { file: "file_fixtureGone-01".into() }));
    let too_large = r#"{"type":"error","error":{"type":"request_too_large","message":"The file is too large."}}"#;
    assert!(matches!(files::uploaded(&reply(413, too_large)), Err(CallError::Invalid { status: Some(413), .. })));
}

fn transport(server: &ScriptedServer) -> HttpTransport {
    HttpTransport::new(tokio::runtime::Handle::current(), server.connector(), Limits::default())
}

fn credentials() -> Arc<StaticCredentials> {
    let credentials = StaticCredentials::new();
    credentials.set(CredentialHandle::new(3), Token::new("token-1"));
    Arc::new(credentials)
}

#[tokio::test(start_paused = true)]
async fn an_upload_and_its_delete_go_through_the_transport() {
    let server = ScriptedServer::new([Reply::refuse(200, UPLOADED), Reply::refuse(200, DELETED)]);
    let transport = transport(&server);
    let wire = Arc::new(support::wire());
    let endpoint = Endpoint::new("provider.invalid", 443);
    let file = b"%PDF-1.7 a small document".to_vec();

    let (head, form) = wire.upload_file(&upload("notes.pdf", u64::try_from(file.len()).unwrap(), None)).unwrap();
    let body = Body::Form { form, file: Box::new(std::io::Cursor::new(file.clone())) };
    let reply = transport.send(endpoint.clone(), wire.clone(), credentials(), CredentialHandle::new(3), Method::Post, head, body).await.unwrap();
    let uploaded = files::uploaded(&reply.response()).unwrap();

    let head = wire.delete_file(&uploaded.id).unwrap();
    let reply = transport.send(endpoint, wire.clone(), credentials(), CredentialHandle::new(3), Method::Delete, head, Body::Empty).await.unwrap();
    assert_eq!(files::deleted(&reply.response(), &uploaded.id), Ok(()));

    let seen = server.requests();
    assert_eq!((seen[0].method.as_str(), seen[0].path.as_str()), ("POST", FILES_PATH));
    assert_eq!(seen[0].header("authorization"), Some("Bearer token-1"));
    assert!(seen[0].header("content-type").is_some_and(|v| v.starts_with("multipart/form-data; boundary=")));
    assert!(seen[0].body.windows(file.len()).any(|w| w == file.as_slice()), "the file is not in the body");
    assert_eq!((seen[1].method.as_str(), seen[1].path.as_str()), ("DELETE", format!("{FILES_PATH}/{}", uploaded.id).as_str()));
}

#[tokio::test(start_paused = true)]
async fn a_delete_of_a_file_the_api_no_longer_has_is_file_gone() {
    let server = ScriptedServer::new([Reply::refuse(404, FILE_GONE).header("content-type", "application/json")]);
    let wire = Arc::new(support::wire());
    let head = wire.delete_file("file_fixtureGone-01").unwrap();
    let error = transport(&server)
        .send(Endpoint::new("provider.invalid", 443), wire, credentials(), CredentialHandle::new(3), Method::Delete, head, Body::Empty)
        .await;
    assert_eq!(error, Err(CallError::FileGone { file: "file_fixtureGone-01".into() }));
}
