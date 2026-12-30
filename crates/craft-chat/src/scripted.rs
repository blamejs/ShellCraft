//! The `testing` feature: a scripted provider server and the doubles that go with it.
//!
//! [`ScriptedServer`] answers each call with the next [`Reply`] of its script, over in-memory
//! connections that its [`Connector`] opens, so tests need no network and run under a paused
//! Tokio clock. A reply streams server-sent events and then finishes, drops the connection or
//! stalls; refuses the call with any status, headers and body; or stalls before its head.
//! [`ScriptedWire`] is a small wire format for the events such a script streams, and
//! [`StaticCredentials`] hands out fixed tokens and counts how often it was asked.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::watch;

use crate::credential::{BoxFuture, CredentialHandle, CredentialSource, Token};
use crate::error::{CallError, Fault, Limit};
use crate::event::{Event, StopReason};
use crate::http::{Connector, Endpoint, Io};
use crate::meter::MeterId;
use crate::reading::{Reading, ReadingSource, Refill, Reported};
use crate::request::{Opaque, Part, Request};
use crate::sse::SseEvent;
use crate::time::ServerTime;
use crate::usage::TokenUsage;
use crate::wire::{Head, Response, StreamDecoder, WireFormat};

/// What a streamed reply does after its last chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Ends the body properly.
    Finish,
    /// Closes the connection in the middle of the body.
    Drop,
    /// Sends nothing more and keeps the connection open until the client closes it.
    Stall,
}

/// One scripted answer to a call.
#[derive(Clone, Debug)]
pub struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    chunks: Vec<Vec<u8>>,
    streamed: bool,
    end: End,
    hold_head: bool,
}

impl Reply {
    /// A 200 reply that streams `chunks` as server-sent events, each written and flushed on its
    /// own, then finishes.
    pub fn stream<I, C>(chunks: I) -> Self
    where
        I: IntoIterator<Item = C>,
        C: Into<Vec<u8>>,
    {
        Self {
            status: 200,
            headers: vec![("content-type".into(), "text/event-stream".into())],
            chunks: chunks.into_iter().map(Into::into).collect(),
            streamed: true,
            end: End::Finish,
            hold_head: false,
        }
    }

    /// A reply with `status` and `body`, sent whole.
    pub fn refuse(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self { status, headers: Vec::new(), chunks: vec![body.into()], streamed: false, end: End::Finish, hold_head: false }
    }

    /// A reply that never sends its head and keeps the connection open until the client closes
    /// it.
    pub fn stall_before_head() -> Self {
        Self { status: 200, headers: Vec::new(), chunks: Vec::new(), streamed: false, end: End::Stall, hold_head: true }
    }

    /// Adds a header.
    #[must_use]
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Sets what a streamed reply does after its last chunk.
    #[must_use]
    pub fn then(mut self, end: End) -> Self {
        self.end = end;
        self
    }
}

/// A request the server received.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    /// The request method, such as `POST`.
    pub method: String,
    /// The request path.
    pub path: String,
    /// The headers, as name in lowercase and value.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
}

impl Seen {
    /// The value of the first header named `name`, compared without case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// The largest request the server reads, in bytes. A larger one is answered with 413.
const MAX_REQUEST: usize = 64 << 20;

#[derive(Debug)]
struct Shared {
    replies: Mutex<VecDeque<Reply>>,
    seen: Mutex<Vec<Seen>>,
    closed: watch::Sender<usize>,
    connections: AtomicUsize,
}

/// A provider server that answers calls from a script. Cloning it shares the script.
#[derive(Clone, Debug)]
pub struct ScriptedServer {
    shared: Arc<Shared>,
}

impl ScriptedServer {
    /// A server that answers calls with `replies`, in order. A call after the last reply is
    /// answered with 500.
    pub fn new(replies: impl IntoIterator<Item = Reply>) -> Self {
        let (closed, _) = watch::channel(0);
        Self {
            shared: Arc::new(Shared {
                replies: Mutex::new(replies.into_iter().collect()),
                seen: Mutex::new(Vec::new()),
                closed,
                connections: AtomicUsize::new(0),
            }),
        }
    }

    /// Adds `reply` to the end of the script.
    pub fn push(&self, reply: Reply) {
        self.shared.replies.lock().unwrap_or_else(PoisonError::into_inner).push_back(reply);
    }

    /// The requests received so far, in order.
    pub fn requests(&self) -> Vec<Seen> {
        self.shared.seen.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// How many connections have been opened.
    pub fn connections(&self) -> usize {
        self.shared.connections.load(Ordering::SeqCst)
    }

    /// Waits until `count` connections have been closed.
    pub async fn closed(&self, count: usize) {
        let mut rx = self.shared.closed.subscribe();
        // The sender lives as long as `self`, so the wait ends only when the count is reached.
        let _ = rx.wait_for(|closed| *closed >= count).await;
    }

    /// A connector whose connections reach this server, whatever the endpoint. It must be used
    /// on a Tokio runtime, where it starts one task per connection.
    pub fn connector(&self) -> Arc<dyn Connector> {
        Arc::new(self.clone())
    }

    async fn serve(self, mut io: DuplexStream) {
        if let Some(seen) = read_request(&mut io).await {
            let reply = match seen {
                Ok(seen) => {
                    // The request is recorded and its reply taken under both locks, so the order of
                    // `requests()` is the order in which replies went out. Only this function
                    // holds both, `replies` first.
                    let mut replies = self.shared.replies.lock().unwrap_or_else(PoisonError::into_inner);
                    self.shared.seen.lock().unwrap_or_else(PoisonError::into_inner).push(seen);
                    replies.pop_front().unwrap_or_else(|| Reply::refuse(500, "the script has no reply left"))
                }
                Err(status) => Reply::refuse(status, "the request could not be read"),
            };
            // A write fails only when the client has closed the connection, which ends the reply.
            let _ = write_reply(&mut io, &reply).await;
        }
        drop(io);
        self.shared.closed.send_modify(|closed| *closed += 1);
    }
}

impl Connector for ScriptedServer {
    fn connect<'a>(&'a self, _endpoint: &'a Endpoint) -> BoxFuture<'a, Result<Box<dyn Io>, Fault>> {
        Box::pin(async move {
            let (client, server) = tokio::io::duplex(64 << 10);
            self.shared.connections.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(self.clone().serve(server));
            Ok(Box::new(client) as Box<dyn Io>)
        })
    }
}

/// Reads one request. `None` when the client closed first; `Err` with the status to answer when
/// the request cannot be read.
async fn read_request(io: &mut DuplexStream) -> Option<Result<Seen, u16>> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8 << 10];
    let (method, path, headers, start) = loop {
        let n = io.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(chunk.get(..n).unwrap_or_default());
        let mut slots = [httparse::EMPTY_HEADER; 64];
        let mut parsed = httparse::Request::new(&mut slots);
        match parsed.parse(&buf) {
            Ok(httparse::Status::Complete(start)) => {
                let method = parsed.method.unwrap_or_default().to_owned();
                let path = parsed.path.unwrap_or_default().to_owned();
                let headers: Vec<(String, String)> =
                    parsed.headers.iter().map(|h| (h.name.to_ascii_lowercase(), String::from_utf8_lossy(h.value).into_owned())).collect();
                break (method, path, headers, start);
            }
            Ok(httparse::Status::Partial) if buf.len() < MAX_REQUEST => {}
            Ok(httparse::Status::Partial) => return Some(Err(413)),
            Err(_) => return Some(Err(400)),
        }
    };
    let length = headers.iter().find(|(n, _)| n == "content-length").and_then(|(_, v)| v.trim().parse::<usize>().ok()).unwrap_or(0);
    // The head counts toward the limit too, and a head that ends past it is refused on its own.
    if MAX_REQUEST.checked_sub(start).is_none_or(|room| length > room) {
        return Some(Err(413));
    }
    let mut body = buf.split_off(start.min(buf.len()));
    while body.len() < length {
        let n = io.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(chunk.get(..n).unwrap_or_default());
    }
    body.truncate(length);
    Some(Ok(Seen { method, path, headers, body }))
}

async fn write_reply(io: &mut DuplexStream, reply: &Reply) -> std::io::Result<()> {
    if reply.hold_head {
        return wait_for_close(io).await;
    }
    let mut head = format!("HTTP/1.1 {} Scripted\r\nconnection: close\r\n", reply.status);
    for (name, value) in &reply.headers {
        let _ = write!(head, "{name}: {value}\r\n");
    }
    if reply.streamed {
        head.push_str("transfer-encoding: chunked\r\n\r\n");
        io.write_all(head.as_bytes()).await?;
        io.flush().await?;
        for chunk in reply.chunks.iter().filter(|c| !c.is_empty()) {
            io.write_all(format!("{:x}\r\n", chunk.len()).as_bytes()).await?;
            io.write_all(chunk).await?;
            io.write_all(b"\r\n").await?;
            io.flush().await?;
        }
        match reply.end {
            End::Finish => io.write_all(b"0\r\n\r\n").await?,
            End::Drop => return Ok(()),
            End::Stall => return wait_for_close(io).await,
        }
    } else {
        let body: Vec<u8> = reply.chunks.concat();
        let _ = write!(head, "content-length: {}\r\n\r\n", body.len());
        io.write_all(head.as_bytes()).await?;
        io.write_all(&body).await?;
    }
    io.flush().await
}

/// Reads and drops whatever the client sends until it closes the connection.
async fn wait_for_close(io: &mut DuplexStream) -> std::io::Result<()> {
    let mut sink = [0u8; 1 << 10];
    while io.read(&mut sink).await? > 0 {}
    Ok(())
}

/// A wire format for scripted replies.
///
/// It encodes a request as plain text: the model, then one line per message part, and sends the
/// token as `authorization: Bearer <token>`. It decodes these server-sent events:
///
/// | Event | Data | Decoded as |
/// |-------|------|------------|
/// | `text` | the text | [`Event::Text`] |
/// | `opaque` | the block | [`Event::Opaque`] from provider `scripted` |
/// | `usage` | input and output tokens, separated by a space | [`Event::Usage`] |
/// | `stop` | `end_turn`, `tool_use`, `max_output`, `refused` or another reason | [`Event::Stop`] |
/// | `error` | anything | the provider reported a failure ([`Fault::Provider`]) |
/// | `ping` | anything | nothing |
///
/// Any other event fails the call as [`Fault::Malformed`]. Each response header
/// `x-scripted-reading: <meter> <percent used>` gives a [`Reading`] of that meter with no known
/// reset, read at server time 0; a header that does not read gives none.
///
/// A refused call maps as follows: 401 is [`CallError::Unauthorized`]; 429 is a brief limit when
/// it has a `retry-after` header in whole seconds and an unattributed one otherwise; 404 with a
/// body `file <id>` is [`CallError::FileGone`]; 5xx is [`Fault::Provider`]; any other status is
/// [`CallError::Invalid`].
#[derive(Clone, Copy, Debug, Default)]
pub struct ScriptedWire;

impl ScriptedWire {
    /// One server-sent event in the form this wire format decodes.
    pub fn sse(event: &str, data: &str) -> String {
        let mut out = format!("event: {event}\n");
        for line in data.split('\n') {
            let _ = writeln!(out, "data: {line}");
        }
        out.push('\n');
        out
    }
}

impl WireFormat for ScriptedWire {
    fn encode(&self, request: &Request, body: &mut Vec<u8>) -> Result<Head, CallError> {
        let mut text = format!("model {}\n", request.model);
        for message in &request.messages {
            for part in &message.parts {
                match part {
                    Part::Text(t) => {
                        let _ = writeln!(text, "{:?} text {t}", message.role);
                    }
                    other => {
                        let _ = writeln!(text, "{:?} part {other:?}", message.role);
                    }
                }
            }
        }
        body.extend_from_slice(text.as_bytes());
        Ok(Head {
            path: "/v1/scripted".into(),
            headers: vec![("content-type".into(), "text/plain; charset=utf-8".into()), ("accept".into(), "text/event-stream".into())],
        })
    }

    fn authorize(&self, token: &Token, head: &mut Head) {
        head.headers.push(("authorization".into(), format!("Bearer {}", token.expose())));
    }

    fn decoder(&self) -> Box<dyn StreamDecoder> {
        Box::new(ScriptedDecoder)
    }

    fn classify(&self, response: &Response<'_>) -> CallError {
        let body = String::from_utf8_lossy(response.body);
        match response.status {
            401 => CallError::Unauthorized,
            429 => match response.header("retry-after").and_then(|v| v.trim().parse::<u64>().ok()) {
                Some(seconds) => CallError::Limited(Limit::brief(Duration::from_secs(seconds))),
                None => CallError::Limited(Limit::unattributed(None)),
            },
            404 if body.starts_with("file ") => CallError::FileGone { file: body.get(5..).unwrap_or_default().trim().to_owned() },
            500..=599 => CallError::Transport(Fault::Provider),
            status => CallError::Invalid { status: Some(status), message: body.into_owned() },
        }
    }

    fn readings(&self, response: &Response<'_>) -> Vec<Reading> {
        let source = if (200..300).contains(&response.status) { ReadingSource::CallResponse } else { ReadingSource::LimitError };
        response
            .headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("x-scripted-reading"))
            .filter_map(|(_, value)| {
                let (meter, used) = value.trim().split_once(' ')?;
                let meter = MeterId::new(meter).ok()?;
                let used = used.trim().parse::<f64>().ok()?;
                Reading::new(meter, Reported::UsedPercent(used), Refill::unknown(), ServerTime::from_unix_millis(0), source).ok()
            })
            .collect()
    }
}

struct ScriptedDecoder;

impl StreamDecoder for ScriptedDecoder {
    fn decode(&mut self, event: &SseEvent, out: &mut Vec<Event>) -> Result<(), CallError> {
        match event.event.as_str() {
            "text" => out.push(Event::Text(event.data.clone())),
            "opaque" => out.push(Event::Opaque(Opaque::new("scripted", "", event.data.clone().into_bytes()))),
            "usage" => {
                let mut counts = event.data.split(' ').map(|n| n.trim().parse::<u64>());
                let (Some(Ok(input)), Some(Ok(output)), None) = (counts.next(), counts.next(), counts.next()) else {
                    return Err(CallError::Transport(Fault::Malformed));
                };
                out.push(Event::Usage(TokenUsage { input, output, ..TokenUsage::default() }));
            }
            "stop" => out.push(Event::Stop(match event.data.as_str() {
                "end_turn" => StopReason::EndTurn,
                "tool_use" => StopReason::ToolUse,
                "max_output" => StopReason::MaxOutput,
                "refused" => StopReason::Refused,
                other => StopReason::Other(other.to_owned()),
            })),
            "error" => return Err(CallError::Transport(Fault::Provider)),
            "ping" => {}
            _ => return Err(CallError::Transport(Fault::Malformed)),
        }
        Ok(())
    }
}

/// A credential source with fixed tokens, which counts how often it was asked.
#[derive(Debug, Default)]
pub struct StaticCredentials {
    tokens: Mutex<HashMap<CredentialHandle, Token>>,
    asked: AtomicUsize,
}

impl StaticCredentials {
    /// A source with no tokens.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the token for `handle`, replacing an earlier one, as a renewal would.
    pub fn set(&self, handle: CredentialHandle, token: Token) {
        self.tokens.lock().unwrap_or_else(PoisonError::into_inner).insert(handle, token);
    }

    /// Removes the token for `handle`.
    pub fn remove(&self, handle: CredentialHandle) {
        self.tokens.lock().unwrap_or_else(PoisonError::into_inner).remove(&handle);
    }

    /// How many times a token was asked for.
    pub fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

impl CredentialSource for StaticCredentials {
    fn token(&self, handle: CredentialHandle) -> BoxFuture<'_, Result<Token, CallError>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let token = self.tokens.lock().unwrap_or_else(PoisonError::into_inner).get(&handle).cloned();
        Box::pin(async move { token.ok_or(CallError::Unauthorized) })
    }
}
