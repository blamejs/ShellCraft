//! The HTTP transport against the scripted provider server, under a paused Tokio clock.

use std::sync::Arc;
use std::time::Duration;

use craft_chat::http::{Connector, Endpoint, HttpProvider, HttpTransport, Io, Limits, TlsConnector};
use craft_chat::scripted::{End, Reply, ScriptedServer, ScriptedWire, StaticCredentials};
use craft_chat::{
    BoxFuture, CallError, CredentialHandle, Event, EventStream, EventStreamExt, Fault, LimitKind, Message, Options, Part, Provider, Request, Role,
    SessionKey, StopReason, Token, TokenUsage,
};
use rustls::NamedGroup;
use rustls::server::Acceptor;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::Instant;
use tokio_rustls::LazyConfigAcceptor;

const HANDLE: CredentialHandle = CredentialHandle::new(7);

fn request() -> Arc<Request> {
    Arc::new(Request {
        model: "model-a".into(),
        system: Vec::new(),
        messages: vec![Message { role: Role::User, parts: vec![Part::Text("hello there".into())], cache: Default::default() }],
        tools: Vec::new(),
        options: Options::default(),
        session: SessionKey::new("conversation-1"),
        credential: HANDLE,
    })
}

fn credentials() -> Arc<StaticCredentials> {
    let credentials = StaticCredentials::new();
    credentials.set(HANDLE, Token::new("token-1"));
    Arc::new(credentials)
}

fn transport_with(connector: Arc<dyn Connector>, limits: Limits) -> HttpTransport {
    HttpTransport::new(tokio::runtime::Handle::current(), connector, limits)
}

fn call(server: &ScriptedServer, limits: Limits) -> impl EventStream {
    transport_with(server.connector(), limits).call(Endpoint::new("provider.invalid", 443), Arc::new(ScriptedWire), credentials(), request())
}

/// Every event of a stream, and the error that ended it, if any.
async fn drain(stream: &mut (impl EventStream + ?Sized)) -> (Vec<Event>, Option<CallError>) {
    let mut events = Vec::new();
    while let Some(next) = stream.next_event().await {
        match next {
            Ok(event) => events.push(event),
            Err(error) => {
                assert!(stream.next_event().await.is_none(), "the stream goes on after its error");
                return (events, Some(error));
            }
        }
    }
    (events, None)
}

fn sse(event: &str, data: &str) -> String {
    ScriptedWire::sse(event, data)
}

#[tokio::test(start_paused = true)]
async fn a_reply_streams_in_order_with_the_token_from_the_source() {
    let server =
        ScriptedServer::new([Reply::stream([sse("text", "Hel"), sse("ping", ""), sse("text", "lo"), sse("usage", "12 3"), sse("stop", "end_turn")])]);
    let credentials = credentials();
    let provider = HttpProvider::new(
        transport_with(server.connector(), Limits::default()),
        Endpoint::new("provider.invalid", 443),
        Arc::new(ScriptedWire),
        Arc::clone(&credentials) as _,
    );
    let mut stream = provider.call(request());
    let (events, error) = drain(&mut stream).await;
    assert_eq!(error, None);
    assert_eq!(
        events,
        [
            Event::Text("Hel".into()),
            Event::Text("lo".into()),
            Event::Usage(TokenUsage { input: 12, output: 3, ..TokenUsage::default() }),
            Event::Stop(StopReason::EndTurn),
        ]
    );
    let seen = server.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].header("authorization"), Some("Bearer token-1"));
    assert_eq!(seen[0].header("host"), Some("provider.invalid"));
    assert!(String::from_utf8_lossy(&seen[0].body).contains("hello there"), "the encoded request did not arrive");
    assert_eq!(credentials.asked(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_event_split_across_writes_arrives_whole() {
    let event = sse("text", "caf\u{e9}").replace('\n', "\r\n").into_bytes();
    // Inside the two bytes of the last letter.
    let at = event.iter().position(|&b| b == 0xc3).unwrap() + 1;
    let (a, b) = event.split_at(at);
    let server = ScriptedServer::new([Reply::stream([a.to_vec(), b.to_vec(), sse("stop", "end_turn").into_bytes()])]);
    let (events, error) = drain(&mut call(&server, Limits::default())).await;
    assert_eq!(error, None);
    assert_eq!(events.first(), Some(&Event::Text("caf\u{e9}".into())));
}

#[tokio::test(start_paused = true)]
async fn refusals_before_output_keep_their_kind() {
    let cases = [
        Reply::refuse(429, "slow down").header("retry-after", "3"),
        Reply::refuse(429, "shared limit"),
        Reply::refuse(401, "expired"),
        Reply::refuse(404, "file file_1"),
        Reply::refuse(503, "busy"),
        Reply::refuse(400, "bad request"),
    ];
    let server = ScriptedServer::new(cases);
    let mut errors = Vec::new();
    for _ in 0..6 {
        let (events, error) = drain(&mut call(&server, Limits::default())).await;
        assert!(events.is_empty());
        errors.push(error.unwrap());
    }
    assert!(matches!(&errors[0], CallError::Limited(l) if l.kind() == LimitKind::Brief && l.retry_after() == Some(Duration::from_secs(3))));
    assert!(matches!(&errors[1], CallError::Limited(l) if l.kind() == LimitKind::Unattributed));
    assert_eq!(errors[2], CallError::Unauthorized);
    assert_eq!(errors[3], CallError::FileGone { file: "file_1".into() });
    assert_eq!(errors[4], CallError::Transport(Fault::Provider));
    assert_eq!(errors[5], CallError::Invalid { status: Some(400), message: "bad request".into() });
    assert!(errors[..5].iter().all(CallError::refused_before_output));
}

#[tokio::test(start_paused = true)]
async fn a_failure_after_output_is_broke_after_output() {
    let cases = [
        (Reply::stream([sse("text", "partial")]).then(End::Drop), Fault::Closed),
        (Reply::stream([sse("text", "partial")]), Fault::Closed),
        (Reply::stream([sse("opaque", "block"), sse("error", "overloaded")]), Fault::Provider),
        (Reply::stream([sse("text", "partial"), sse("unknown", "")]), Fault::Malformed),
    ];
    for (i, (reply, fault)) in cases.into_iter().enumerate() {
        let server = ScriptedServer::new([reply]);
        let (events, error) = drain(&mut call(&server, Limits::default())).await;
        assert!(events.iter().any(Event::is_output), "case {i} delivered no output");
        assert_eq!(error, Some(CallError::BrokeAfterOutput(fault)), "case {i}");
    }
}

/// [`ScriptedWire`], whose decoder yields text on both sides of a stop before returning an error.
struct StopThenFail;

struct StopThenFailDecoder;

impl craft_chat::StreamDecoder for StopThenFailDecoder {
    fn decode(&mut self, _event: &craft_chat::SseEvent, out: &mut Vec<Event>) -> Result<(), CallError> {
        out.extend([Event::Text("partial".into()), Event::Stop(StopReason::EndTurn), Event::Text("after".into())]);
        Err(CallError::Transport(Fault::Malformed))
    }
}

impl craft_chat::WireFormat for StopThenFail {
    fn encode(&self, request: &Request, body: &mut Vec<u8>) -> Result<craft_chat::Head, CallError> {
        craft_chat::WireFormat::encode(&ScriptedWire, request, body)
    }

    fn authorize(&self, token: &Token, head: &mut craft_chat::Head) {
        craft_chat::WireFormat::authorize(&ScriptedWire, token, head);
    }

    fn decoder(&self) -> Box<dyn craft_chat::StreamDecoder> {
        Box::new(StopThenFailDecoder)
    }

    fn classify(&self, response: &craft_chat::Response<'_>) -> CallError {
        craft_chat::WireFormat::classify(&ScriptedWire, response)
    }
}

#[tokio::test(start_paused = true)]
async fn an_error_decoded_with_the_stop_still_fails_the_call() {
    let server = ScriptedServer::new([Reply::stream([sse("text", "any")])]);
    let mut stream = transport_with(server.connector(), Limits::default()).call(
        Endpoint::new("provider.invalid", 443),
        Arc::new(StopThenFail),
        credentials(),
        request(),
    );
    let (events, error) = drain(&mut stream).await;
    assert_eq!(events, vec![Event::Text("partial".into()), Event::Text("after".into())]);
    assert_eq!(error, Some(CallError::BrokeAfterOutput(Fault::Malformed)), "the error decoded with the stop is lost");
}

#[tokio::test(start_paused = true)]
async fn a_failure_before_output_can_be_sent_again() {
    let cases = [
        (Reply::stream([sse("ping", "")]).then(End::Drop), Fault::Closed),
        (Reply::stream([sse("usage", "1 0"), sse("error", "overloaded")]), Fault::Provider),
        (Reply::refuse(200, "{\"not\": \"a stream\"}").header("content-type", "application/json"), Fault::Malformed),
        (Reply::refuse(200, ScriptedWire::sse("text", "x")).header("content-type", "text/event-streaming"), Fault::Malformed),
    ];
    for (i, (reply, fault)) in cases.into_iter().enumerate() {
        let server = ScriptedServer::new([reply]);
        let (events, error) = drain(&mut call(&server, Limits::default())).await;
        assert!(!events.iter().any(Event::is_output), "case {i} delivered output");
        assert_eq!(error, Some(CallError::Transport(fault)), "case {i}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_event_over_the_limit_fails_the_call() {
    let server = ScriptedServer::new([Reply::stream([sse("text", &"x".repeat(4096)), sse("stop", "end_turn")])]);
    let limits = Limits { max_event: 1024, ..Limits::default() };
    let (events, error) = drain(&mut call(&server, limits)).await;
    assert!(events.is_empty());
    assert_eq!(error, Some(CallError::Transport(Fault::Malformed)));
}

#[tokio::test(start_paused = true)]
async fn events_before_a_malformed_event_are_delivered() {
    let oversized = format!("data: {}\n", "x".repeat(4096));
    let limits = Limits { max_event: 1024, ..Limits::default() };
    let cases = [
        (sse("text", "kept") + &oversized, vec![Event::Text("kept".into())], Some(CallError::BrokeAfterOutput(Fault::Malformed))),
        (sse("text", "kept") + &sse("stop", "end_turn") + &oversized, vec![Event::Text("kept".into()), Event::Stop(StopReason::EndTurn)], None),
        (sse("text", "kept") + "data: unnamed\n\n", vec![Event::Text("kept".into())], Some(CallError::BrokeAfterOutput(Fault::Malformed))),
    ];
    for (i, (chunk, expected, expected_error)) in cases.into_iter().enumerate() {
        let server = ScriptedServer::new([Reply::stream([chunk])]);
        let (events, error) = drain(&mut call(&server, limits)).await;
        assert_eq!(events, expected, "case {i}");
        assert_eq!(error, expected_error, "case {i}");
    }
}

#[tokio::test(start_paused = true)]
async fn readings_from_the_response_head_arrive_first_and_a_full_queue_does_not_use_up_the_deadline() {
    let server = ScriptedServer::new([Reply::stream([": waiting\n".to_string()])
        .header("x-scripted-reading", "five_hour 40")
        .header("x-scripted-reading", "seven_day 12.5")
        .header("x-scripted-reading", "requests 3")
        .then(End::Stall)]);
    let limits = Limits { ring: 1, ..Limits::default() };
    let pause = limits.first_event * 2;
    let start = Instant::now();
    let mut stream = call(&server, limits);
    tokio::time::sleep(pause).await;
    let (events, error) = drain(&mut stream).await;
    assert_eq!(events.len(), 3);
    assert!(events.iter().all(|e| matches!(e, Event::Reading(_))));
    assert_eq!(error, Some(CallError::Transport(Fault::Timeout)));
    assert!(start.elapsed() >= pause + limits.first_event, "the time spent waiting for the caller counted against the first-event deadline");
}

#[tokio::test(start_paused = true)]
async fn an_ipv6_host_is_bracketed_in_the_host_header() {
    let server = ScriptedServer::new([Reply::stream([sse("stop", "end_turn")]), Reply::stream([sse("stop", "end_turn")])]);
    for port in [8443, 443] {
        let transport = transport_with(server.connector(), Limits::default());
        let mut stream = transport.call(Endpoint::new("::1", port), Arc::new(ScriptedWire), credentials(), request());
        assert_eq!(drain(&mut stream).await.1, None);
    }
    let hosts: Vec<Option<String>> = server.requests().iter().map(|s| s.header("host").map(str::to_owned)).collect();
    assert_eq!(hosts, [Some("[::1]:8443".to_owned()), Some("[::1]".to_owned())]);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_sends_no_event_times_out_at_the_first_event_deadline() {
    for reply in [Reply::stall_before_head(), Reply::stream([": comment\n".to_string()]).then(End::Stall)] {
        let server = ScriptedServer::new([reply]);
        let limits = Limits::default();
        let start = Instant::now();
        let (events, error) = drain(&mut call(&server, limits)).await;
        assert!(events.is_empty());
        assert_eq!(error, Some(CallError::Transport(Fault::Timeout)));
        assert!(start.elapsed() >= limits.first_event, "the call gave up before the first-event deadline");
    }
}

#[tokio::test(start_paused = true)]
async fn a_stream_that_stalls_after_output_times_out_between_events() {
    let server = ScriptedServer::new([Reply::stream([sse("text", "partial")]).then(End::Stall)]);
    let limits = Limits::default();
    let mut stream = call(&server, limits);
    assert_eq!(stream.next_event().await, Some(Ok(Event::Text("partial".into()))));
    let start = Instant::now();
    assert_eq!(stream.next_event().await, Some(Err(CallError::BrokeAfterOutput(Fault::Timeout))));
    assert!(start.elapsed() >= limits.between_events, "the call gave up before the idle limit");
    assert!(start.elapsed() < limits.first_event, "the first-event deadline was used after the first event");
}

#[tokio::test(start_paused = true)]
async fn a_reader_that_pauses_does_not_make_the_call_time_out() {
    let mut chunks: Vec<String> = (0..600).map(|i| sse("text", &i.to_string())).collect();
    chunks.push(sse("stop", "end_turn"));
    let server = ScriptedServer::new([Reply::stream(chunks)]);
    let limits = Limits::default();
    let mut stream = call(&server, limits);
    assert_eq!(stream.next_event().await, Some(Ok(Event::Text("0".into()))));
    tokio::time::sleep(limits.first_event * 10).await;
    let (events, error) = drain(&mut stream).await;
    assert_eq!(error, None);
    assert_eq!(events.len(), 600, "599 texts and the stop");
    assert_eq!(events.last(), Some(&Event::Stop(StopReason::EndTurn)));
}

#[tokio::test(start_paused = true)]
async fn dropping_the_stream_closes_the_connection() {
    let server = ScriptedServer::new([Reply::stream([sse("text", "partial")]).then(End::Stall)]);
    let mut stream = call(&server, Limits::default());
    assert_eq!(stream.next_event().await, Some(Ok(Event::Text("partial".into()))));
    let start = Instant::now();
    drop(stream);
    server.closed(1).await;
    assert_eq!(server.connections(), 1);
    assert!(start.elapsed() < Limits::default().between_events, "the connection stayed open until the idle limit");
}

#[tokio::test(start_paused = true)]
async fn a_missing_credential_fails_before_connecting() {
    let server = ScriptedServer::new([Reply::stream([sse("stop", "end_turn")])]);
    let transport = transport_with(server.connector(), Limits::default());
    let mut stream = transport.call(Endpoint::new("provider.invalid", 443), Arc::new(ScriptedWire), Arc::new(StaticCredentials::new()), request());
    let (events, error) = drain(&mut stream).await;
    assert!(events.is_empty());
    assert_eq!(error, Some(CallError::Unauthorized));
    assert_eq!(server.connections(), 0, "the call connected without a credential");
}

struct NeverConnects;

impl Connector for NeverConnects {
    fn connect<'a>(&'a self, _endpoint: &'a Endpoint) -> BoxFuture<'a, Result<Box<dyn Io>, Fault>> {
        Box::pin(std::future::pending())
    }
}

#[tokio::test(start_paused = true)]
async fn a_connection_that_never_opens_times_out() {
    let limits = Limits::default();
    let transport = transport_with(Arc::new(NeverConnects), limits);
    let start = Instant::now();
    let mut stream = transport.call(Endpoint::new("provider.invalid", 443), Arc::new(ScriptedWire), credentials(), request());
    let (_, error) = drain(&mut stream).await;
    assert_eq!(error, Some(CallError::Transport(Fault::Timeout)));
    assert!(start.elapsed() >= limits.connect && start.elapsed() < limits.first_event);
}

#[tokio::test(start_paused = true)]
async fn the_scripted_server_counts_the_head_toward_its_request_limit() {
    // The scripted server reads at most 64 MiB per request, head included. A body of exactly
    // 64 MiB leaves no room for the head, so the server answers 413 without reading the body.
    let server = ScriptedServer::new([Reply::stream([sse("stop", "end_turn")])]);
    let mut io = server.connector().connect(&Endpoint::new("provider.invalid", 443)).await.unwrap();
    let head = format!("POST /v1/scripted HTTP/1.1\r\nhost: provider.invalid\r\ncontent-length: {}\r\n\r\n", 64usize << 20);
    io.write_all(head.as_bytes()).await.unwrap();
    // Closing the write side makes a server that waits for the body see the end of the request.
    io.shutdown().await.unwrap();
    let mut reply = Vec::new();
    io.read_to_end(&mut reply).await.unwrap();
    assert!(reply.starts_with(b"HTTP/1.1 413 "), "the server answered {:?}", String::from_utf8_lossy(&reply));
    assert!(server.requests().is_empty(), "the server recorded the request it refused");
}

#[tokio::test]
async fn the_tls_connector_reports_a_refused_port_and_a_server_without_tls() {
    let connector = TlsConnector::new().unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let refused = connector.connect(&Endpoint::new("127.0.0.1", port)).await.err();
    assert_eq!(refused, Some(Fault::Connect));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = socket.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n").await;
    });
    let plain = connector.connect(&Endpoint::new("127.0.0.1", port)).await.err();
    assert_eq!(plain, Some(Fault::Tls));
    server.await.unwrap();
}

#[tokio::test]
async fn the_tls_connector_offers_a_post_quantum_key_exchange_first_and_classical_ones_after() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    // The server reads the client's first message and closes the connection.
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let start = LazyConfigAcceptor::new(Acceptor::default(), socket).await.unwrap();
        start.client_hello().named_groups().unwrap().to_vec()
    });
    let closed = TlsConnector::new().unwrap().connect(&Endpoint::new("127.0.0.1", port)).await.err();
    assert_eq!(closed, Some(Fault::Tls));
    let groups = server.await.unwrap();
    assert_eq!(groups.first(), Some(&NamedGroup::X25519MLKEM768), "the client offered {groups:?}");
    assert!(groups.contains(&NamedGroup::X25519), "the client offered {groups:?}");
}
