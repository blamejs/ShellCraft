//! `HttpTransport::send` against the scripted provider server, under a paused Tokio clock: a form
//! whose file is read as it is sent, a file shorter or longer than stated, a file that stops or
//! trickles, replies over the limit, refusals, and replies that arrive before the whole request.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use craft_chat::http::{Body, Connector, Endpoint, HttpTransport, Io, Limits};
use craft_chat::scripted::{Reply, ScriptedServer, ScriptedWire, StaticCredentials};
use craft_chat::{BoxFuture, CallError, CredentialHandle, Fault, Form, Head, Method, Token};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

const HANDLE: CredentialHandle = CredentialHandle::new(7);

fn transport(server: &ScriptedServer, limits: Limits) -> HttpTransport {
    HttpTransport::new(tokio::runtime::Handle::current(), server.connector(), limits)
}

async fn send(transport: &HttpTransport, method: Method, body: Body) -> Result<craft_chat::http::Reply, CallError> {
    let credentials = StaticCredentials::new();
    credentials.set(HANDLE, Token::new("token-1"));
    let head = Head { path: "/v1/files".into(), headers: vec![("x-version".into(), "1".into())] };
    transport.send(Endpoint::new("provider.invalid", 443), Arc::new(ScriptedWire), Arc::new(credentials), HANDLE, method, head, body).await
}

fn form_of(bytes: Vec<u8>, stated: u64) -> Body {
    Body::Form { form: Form::new("file", "data.bin", Some("application/octet-stream".into()), stated), file: Box::new(std::io::Cursor::new(bytes)) }
}

#[tokio::test(start_paused = true)]
async fn a_form_is_sent_with_its_file_whole_between_the_parts() {
    // More than one 64 KiB piece, with bytes that differ from piece to piece.
    let file: Vec<u8> = (0..200_000u32).map(|i| u8::try_from(i % 251).unwrap()).collect();
    let server = ScriptedServer::new([Reply::refuse(200, r#"{"ok":true}"#)]);
    let reply = send(&transport(&server, Limits::default()), Method::Post, form_of(file.clone(), u64::try_from(file.len()).unwrap())).await.unwrap();
    assert_eq!(reply.response().body, br#"{"ok":true}"#);

    let seen = &server.requests()[0];
    assert_eq!((seen.method.as_str(), seen.path.as_str()), ("POST", "/v1/files"));
    assert_eq!(seen.header("authorization"), Some("Bearer token-1"));
    assert_eq!(seen.header("x-version"), Some("1"));
    let content_type = seen.header("content-type").unwrap();
    let boundary = content_type.strip_prefix("multipart/form-data; boundary=\"").and_then(|v| v.strip_suffix('"')).unwrap().to_owned();
    assert_eq!(seen.header("content-length"), Some(seen.body.len().to_string().as_str()));
    let start = seen.body.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    assert_eq!(seen.body.get(start..start + file.len()), Some(file.as_slice()), "the file's bytes changed on the way");
    assert_eq!(seen.body.get(start + file.len()..), Some(format!("\r\n--{boundary}--\r\n").as_bytes()));
}

#[tokio::test(start_paused = true)]
async fn each_form_gets_its_own_boundary() {
    let server = ScriptedServer::new([Reply::refuse(200, "{}"), Reply::refuse(200, "{}")]);
    let transport = transport(&server, Limits::default());
    send(&transport, Method::Post, form_of(vec![1], 1)).await.unwrap();
    send(&transport, Method::Post, form_of(vec![1], 1)).await.unwrap();
    let seen = server.requests();
    assert_ne!(seen[0].header("content-type"), seen[1].header("content-type"));
}

#[tokio::test(start_paused = true)]
async fn a_file_that_differs_from_its_stated_length_is_not_sent() {
    for (bytes, stated, says) in [(vec![7; 5], 10, "ended before"), (vec![7; 10], 5, "longer than")] {
        let server = ScriptedServer::new([Reply::refuse(200, "{}")]);
        let error = send(&transport(&server, Limits::default()), Method::Post, form_of(bytes, stated)).await.unwrap_err();
        assert!(matches!(&error, CallError::Invalid { status: None, message } if message.contains(says)), "{error:?}");
        assert!(server.requests().is_empty(), "the server read a whole request");
    }
}

#[tokio::test(start_paused = true)]
async fn a_file_that_stops_times_out_and_one_that_trickles_does_not() {
    let limits = Limits::default();

    // The writer is kept but never writes, so the file never yields its bytes.
    let (_writer, reader) = tokio::io::duplex(16);
    let server = ScriptedServer::new([Reply::refuse(200, "{}")]);
    let body = Body::Form { form: Form::new("file", "a.bin", None, 4), file: Box::new(reader) };
    assert_eq!(send(&transport(&server, limits), Method::Post, body).await, Err(CallError::Transport(Fault::Timeout)));

    // One byte at a time, each well inside the idle limit, for longer than the limit in all.
    let (mut writer, reader) = tokio::io::duplex(16);
    tokio::spawn(async move {
        for _ in 0..4 {
            tokio::time::sleep(limits.between_events / 2).await;
            writer.write_all(&[1]).await.unwrap();
        }
    });
    let server = ScriptedServer::new([Reply::refuse(200, "{}")]);
    let body = Body::Form { form: Form::new("file", "a.bin", None, 4), file: Box::new(reader) };
    assert!(send(&transport(&server, limits), Method::Post, body).await.is_ok(), "a file that keeps moving timed out");
}

#[tokio::test(start_paused = true)]
async fn an_upload_times_out_one_idle_limit_after_its_last_progress() {
    let limits = Limits::default();
    let start = tokio::time::Instant::now();
    let wrote = start + limits.between_events / 2;
    // One byte halfway through the first idle limit, then nothing more.
    let (mut writer, reader) = tokio::io::duplex(16);
    tokio::spawn(async move {
        tokio::time::sleep_until(wrote).await;
        writer.write_all(&[1]).await.unwrap();
        // The writer stays open, so the file neither ends nor yields more.
        std::future::pending::<()>().await;
    });
    let server = ScriptedServer::new([Reply::refuse(200, "{}")]);
    let transport = transport(&server, limits);
    let body = Body::Form { form: Form::new("file", "a.bin", None, 4), file: Box::new(reader) };
    let mut call = std::pin::pin!(send(&transport, Method::Post, body));
    let second = Duration::from_secs(1);
    let early = tokio::time::timeout_at(wrote + limits.between_events - second, call.as_mut()).await;
    assert!(early.is_err(), "the upload ended before one idle limit after the byte: {early:?}");
    let late = tokio::time::timeout_at(wrote + limits.between_events + second, call.as_mut()).await;
    assert_eq!(late.ok(), Some(Err(CallError::Transport(Fault::Timeout))), "the idle limit did not run from the last progress");
}

#[tokio::test(start_paused = true)]
async fn a_reply_over_the_limit_is_malformed() {
    let limits = Limits { max_reply: 1024, ..Limits::default() };
    let server = ScriptedServer::new([Reply::refuse(200, vec![b'x'; 1024]), Reply::refuse(200, vec![b'x'; 1025])]);
    let transport = transport(&server, limits);
    assert_eq!(send(&transport, Method::Delete, Body::Empty).await.unwrap().response().body.len(), 1024);
    assert_eq!(send(&transport, Method::Delete, Body::Empty).await, Err(CallError::Transport(Fault::Malformed)));
}

#[tokio::test(start_paused = true)]
async fn a_delete_has_no_body_and_a_refusal_goes_to_the_wire_format() {
    let server = ScriptedServer::new([Reply::refuse(404, "file f-1")]);
    let error = send(&transport(&server, Limits::default()), Method::Delete, Body::Empty).await;
    assert_eq!(error, Err(CallError::FileGone { file: "f-1".into() }));
    let seen = &server.requests()[0];
    assert_eq!(seen.method, "DELETE");
    assert!(seen.body.is_empty());
}

/// Hands out one connection.
struct OneConnection(Mutex<Option<DuplexStream>>);

impl Connector for OneConnection {
    fn connect<'a>(&'a self, _endpoint: &'a Endpoint) -> BoxFuture<'a, Result<Box<dyn Io>, Fault>> {
        let io = self.0.lock().unwrap().take().expect("a second connection was opened");
        Box::pin(async move { Ok(Box::new(io) as Box<dyn Io>) })
    }
}

/// A transport, and the server end of the one connection it opens.
fn connected(limits: Limits) -> (HttpTransport, DuplexStream) {
    let (client, server) = tokio::io::duplex(64 << 10);
    (HttpTransport::new(tokio::runtime::Handle::current(), Arc::new(OneConnection(Mutex::new(Some(client)))), limits), server)
}

/// Reads the request's head, and maybe some of its body, then sends `reply`. Returns what it read.
async fn answer_early(server: &mut DuplexStream, reply: &str) -> Vec<u8> {
    let mut read = Vec::new();
    while !read.windows(4).any(|w| w == b"\r\n\r\n") {
        assert!(server.read_buf(&mut read).await.unwrap() > 0, "the connection closed before the request's head");
    }
    server.write_all(reply.as_bytes()).await.unwrap();
    read
}

const EARLY: &str = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}";

#[tokio::test(start_paused = true)]
async fn an_early_reply_is_returned_once_the_whole_file_is_sent() {
    let (transport, mut server) = connected(Limits::default());
    let (mut writer, reader) = tokio::io::duplex(16);
    let body = Body::Form { form: Form::new("file", "a.bin", None, 4), file: Box::new(reader) };
    let serve = async {
        let mut read = answer_early(&mut server, EARLY).await;
        // The file's bytes come only after the reply.
        writer.write_all(b"last").await.unwrap();
        drop(writer);
        server.read_to_end(&mut read).await.unwrap();
        read
    };
    let (reply, read) = tokio::join!(send(&transport, Method::Post, body), serve);
    assert_eq!(reply.unwrap().response().body, b"{}");
    assert!(read.windows(4).any(|w| w == b"last") && read.ends_with(b"--\r\n"), "the server got only part of the form");
}

#[tokio::test(start_paused = true)]
async fn an_early_reply_is_read_while_the_file_is_sent() {
    // The server reads on only once its reply, too long for the buffers on the way, is written.
    let long = 4 << 20;
    let (transport, mut server) = connected(Limits { max_reply: long, ..Limits::default() });
    let answer = format!("HTTP/1.1 200 OK\r\ncontent-length: {long}\r\n\r\n{}", "x".repeat(long));
    let serve = async {
        let mut read = answer_early(&mut server, &answer).await;
        server.read_to_end(&mut read).await.unwrap();
        read
    };
    let (reply, read) = tokio::join!(send(&transport, Method::Post, form_of(vec![7; 600_000], 600_000)), serve);
    assert_eq!(reply.map(|reply| reply.response().body.len()), Ok(long));
    assert!(read.ends_with(b"--\r\n"), "the server got only part of the form");
}

#[tokio::test(start_paused = true)]
async fn an_upload_the_server_takes_slowly_does_not_time_out() {
    let limits = Limits::default();
    let (transport, mut server) = connected(limits);
    let start = tokio::time::Instant::now();
    let serve = async {
        let mut read = answer_early(&mut server, EARLY).await;
        // Each piece is taken well inside the idle limit.
        let mut piece = vec![0; 16 << 10];
        while !read.ends_with(b"--\r\n") {
            tokio::time::advance(limits.between_events / 2).await;
            let taken = server.read(&mut piece).await.unwrap();
            assert!(taken > 0, "the connection closed before the end of the form");
            read.extend_from_slice(&piece[..taken]);
        }
    };
    let (reply, ()) = tokio::join!(send(&transport, Method::Post, form_of(vec![7; 200_000], 200_000)), serve);
    assert!(reply.is_ok(), "an upload that keeps moving failed: {reply:?}");
    assert!(start.elapsed() > limits.first_event + limits.between_events, "the server took the form too fast to show anything");
}

#[tokio::test(start_paused = true)]
async fn the_reply_limit_runs_from_the_end_of_the_request() {
    // A reply limit shorter than the idle limit, and a server that takes requests but never answers.
    let limits = Limits { first_event: Limits::default().between_events / 2, ..Limits::default() };
    for (method, body) in [(Method::Delete, Body::Empty), (Method::Post, form_of(vec![7; 10], 10))] {
        let server = ScriptedServer::new([Reply::stall_before_head()]);
        let start = tokio::time::Instant::now();
        assert_eq!(send(&transport(&server, limits), method, body).await, Err(CallError::Transport(Fault::Timeout)));
        assert!(start.elapsed() < limits.between_events, "the wait for the reply ran to the idle limit");
    }
}

#[tokio::test(start_paused = true)]
async fn an_early_reply_does_not_make_an_unfinished_upload_a_success() {
    let timed_out = Err(CallError::Transport(Fault::Timeout));

    // The file never yields its bytes.
    let (transport, mut server) = connected(Limits::default());
    let (_writer, reader) = tokio::io::duplex(16);
    let body = Body::Form { form: Form::new("file", "a.bin", None, 4), file: Box::new(reader) };
    let (reply, _) = tokio::join!(send(&transport, Method::Post, body), answer_early(&mut server, EARLY));
    assert_eq!(reply, timed_out, "the file was still being read");

    // The file ends short after the reply.
    let (transport, mut server) = connected(Limits::default());
    let (writer, reader) = tokio::io::duplex(16);
    let body = Body::Form { form: Form::new("file", "a.bin", None, 4), file: Box::new(reader) };
    let serve = async {
        answer_early(&mut server, EARLY).await;
        drop(writer);
    };
    let (reply, ()) = tokio::join!(send(&transport, Method::Post, body), serve);
    assert!(matches!(&reply, Err(CallError::Invalid { status: None, message }) if message.contains("ended before")), "{reply:?}");

    // The whole file is read, but more of it than the connection holds is never taken.
    let (transport, mut server) = connected(Limits::default());
    let (reply, _) = tokio::join!(send(&transport, Method::Post, form_of(vec![7; 200_000], 200_000)), answer_early(&mut server, EARLY));
    assert_eq!(reply, timed_out, "the end of the form was never written");
}

#[tokio::test(start_paused = true)]
async fn a_refusal_is_classified_once_its_kept_prefix_is_read() {
    // Each refusal states a longer body than it sends, then stays silent.
    for (max_error_body, reply, error) in [
        (0, "HTTP/1.1 401 No\r\ncontent-length: 100\r\n\r\n", CallError::Unauthorized),
        (8, "HTTP/1.1 404 No\r\ncontent-length: 100\r\n\r\nfile f-1", CallError::FileGone { file: "f-1".into() }),
    ] {
        let limits = Limits { max_error_body, ..Limits::default() };
        let (transport, mut server) = connected(limits);
        let start = tokio::time::Instant::now();
        let (refused, _) = tokio::join!(send(&transport, Method::Delete, Body::Empty), answer_early(&mut server, reply));
        assert_eq!(refused, Err(error));
        assert!(start.elapsed() < limits.between_events, "the request waited for more of the body than it keeps");
    }
}

#[tokio::test(start_paused = true)]
async fn dropping_the_request_closes_its_connection() {
    let (_writer, reader) = tokio::io::duplex(16);
    let server = ScriptedServer::new([Reply::refuse(200, "{}")]);
    let transport = transport(&server, Limits::default());
    let body = Body::Form { form: Form::new("file", "a.bin", None, 4), file: Box::new(reader) };
    let waited = tokio::time::timeout(Duration::from_secs(1), send(&transport, Method::Post, body)).await;
    assert!(waited.is_err(), "the request ended on its own");
    server.closed(1).await;
}
