//! The `http` feature: streaming model calls over HTTP/1.1 and server-sent events.
//!
//! [`HttpTransport`] sends one call per connection. It encodes the request with the provider's
//! [`WireFormat`], asks the [`CredentialSource`] for the token right before sending, connects
//! through a [`Connector`] ([`TlsConnector`] for providers), and decodes the reply's server-sent
//! events into [`Event`]s.
//!
//! # Threads and queues
//!
//! Each call runs as one task on the Tokio runtime the transport was made with, plus one task
//! that drives its connection. Decoded events go into a bounded queue of [`Limits::ring`] events
//! (256 by default) that the caller reads through the returned [`HttpStream`]. When the queue is
//! full the task stops reading the socket until the caller takes an event, so a slow reader
//! slows the provider down rather than growing memory. Dropping the stream stops the task and
//! closes the connection.
//!
//! # Deadlines
//!
//! - [`Limits::connect`] (10 s) covers the TCP connection and the TLS handshake.
//! - [`Limits::first_event`] (120 s) runs from the moment the request is sent until the first
//!   server-sent event, the response head included.
//! - [`Limits::between_events`] (90 s) limits each wait for more bytes once an event has
//!   arrived.
//!
//! The deadlines run only while the task is waiting on the connection. Time the task spends
//! waiting for room in a full queue does not count, so a caller that pauses reading never makes
//! a call time out.
//!
//! # Errors
//!
//! A failure before any output keeps its [`CallError`] kind, so the caller may send the call
//! again. Once an output event ([`Event::is_output`]) has been delivered, every failure arrives
//! as [`CallError::BrokeAfterOutput`]. A reply that ends without [`Event::Stop`] fails with
//! [`Fault::Closed`].
//!
//! # Cost
//!
//! Per call: one connection, one request body the size of the encoded conversation, and two
//! tasks. Per event: the bytes are scanned once for line ends, a line that is valid UTF-8 is not
//! copied before the decoder sees it, and each delivered event is one queue slot.
//!
//! # Other requests
//!
//! [`HttpTransport::send`] sends one request that is not a streamed call, such as a file upload
//! or a delete, on its own connection, and returns the whole reply. A [`Form`](crate::Form) body
//! is sent with the file read from the caller's reader in pieces of 64 KiB as the connection takes
//! them, so the file is never held in memory whole. The `send` module describes its deadlines and
//! errors.

mod send;
mod tls;

use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{CONTENT_TYPE, HOST};
use hyper::{Method, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout, timeout_at};

use crate::credential::{BoxFuture, CredentialSource};
use crate::error::{CallError, Fault};
use crate::event::Event;
use crate::provider::{EventStream, Provider};
use crate::request::Request;
use crate::sse::SseDecoder;
use crate::wire::{Response, WireFormat};

pub use send::{Body, Reply};
pub use tls::TlsConnector;

/// The longest first-event deadline used, so that adding it to the current time cannot
/// overflow. A longer [`Limits::first_event`] is cut to this.
const LONGEST_WAIT: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// A host and port to send calls to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Endpoint {
    host: String,
    port: u16,
}

impl Endpoint {
    /// The endpoint at `host` and `port`. `host` is a DNS name or an IP address.
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self { host: host.into(), port }
    }

    /// The host.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The `host` header value: the host, in brackets when it is an IPv6 address, followed by the
    /// port unless it is 443.
    fn authority(&self) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        if self.port == 443 { host } else { format!("{host}:{}", self.port) }
    }
}

/// The transport's deadlines and sizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// How long a connection, the TLS handshake included, may take.
    pub connect: Duration,
    /// How long from sending the request until the first server-sent event.
    pub first_event: Duration,
    /// How long each wait for more bytes may take once an event has arrived.
    pub between_events: Duration,
    /// How many decoded events wait for the caller before the transport stops reading.
    pub ring: usize,
    /// The longest line, and the most data in one event, in bytes.
    pub max_event: usize,
    /// How much of a refused call's body is kept for [`WireFormat::classify`], in bytes.
    pub max_error_body: usize,
    /// The largest accepted reply to [`HttpTransport::send`], in bytes. A longer reply fails with
    /// [`Fault::Malformed`].
    pub max_reply: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            first_event: Duration::from_secs(120),
            between_events: Duration::from_secs(90),
            ring: 256,
            max_event: 1 << 20,
            max_error_body: 64 << 10,
            max_reply: 64 << 10,
        }
    }
}

/// A connection's byte stream.
pub trait Io: AsyncRead + AsyncWrite + Send + Unpin + 'static {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> Io for T {}

/// Opens connections to an endpoint.
pub trait Connector: Send + Sync {
    /// Opens a connection to `endpoint`.
    fn connect<'a>(&'a self, endpoint: &'a Endpoint) -> BoxFuture<'a, Result<Box<dyn Io>, Fault>>;
}

/// Sends model calls over HTTP/1.1 and streams their replies. Cloning it is cheap; the clones
/// share the runtime and the connector.
#[derive(Clone)]
pub struct HttpTransport {
    runtime: Handle,
    connector: Arc<dyn Connector>,
    limits: Limits,
}

impl HttpTransport {
    /// A transport that runs its calls on `runtime` and connects through `connector`.
    pub fn new(runtime: Handle, connector: Arc<dyn Connector>, limits: Limits) -> Self {
        Self { runtime, connector, limits }
    }

    /// The transport's limits.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Starts `request` to `endpoint`, encoded by `wire` and sent with the token `credentials`
    /// gives for its handle, and returns the reply as it arrives.
    pub fn call(&self, endpoint: Endpoint, wire: Arc<dyn WireFormat>, credentials: Arc<dyn CredentialSource>, request: Arc<Request>) -> HttpStream {
        let (tx, rx) = mpsc::channel(self.limits.ring.max(1));
        let call = Call { connector: Arc::clone(&self.connector), limits: self.limits, endpoint, wire, credentials, request };
        let runtime = self.runtime.clone();
        let task = self.runtime.spawn(async move {
            let mut out = Out { tx, output: false };
            if let Err(Halt::Failed(error)) = call.run(&runtime, &mut out).await {
                let error = out.settle(error);
                // The caller may have dropped the stream; there is no one left to tell.
                let _ = out.tx.send(Err(error)).await;
            }
        });
        HttpStream { rx, task: AbortOnDrop(task) }
    }
}

/// A [`Provider`] made of a transport, an endpoint, a wire format and a credential source.
#[derive(Clone)]
pub struct HttpProvider {
    transport: HttpTransport,
    endpoint: Endpoint,
    wire: Arc<dyn WireFormat>,
    credentials: Arc<dyn CredentialSource>,
}

impl HttpProvider {
    /// A provider that sends calls to `endpoint` through `transport`.
    pub fn new(transport: HttpTransport, endpoint: Endpoint, wire: Arc<dyn WireFormat>, credentials: Arc<dyn CredentialSource>) -> Self {
        Self { transport, endpoint, wire, credentials }
    }
}

impl Provider for HttpProvider {
    fn call(&self, request: Arc<Request>) -> Box<dyn EventStream> {
        Box::new(self.transport.call(self.endpoint.clone(), Arc::clone(&self.wire), Arc::clone(&self.credentials), request))
    }
}

/// The reply to one call made by [`HttpTransport::call`]. Dropping it cancels the call.
#[derive(Debug)]
pub struct HttpStream {
    rx: mpsc::Receiver<Result<Event, CallError>>,
    task: AbortOnDrop,
}

impl EventStream for HttpStream {
    fn poll_event(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Event, CallError>>> {
        self.rx.poll_recv(cx)
    }
}

impl HttpStream {
    /// True once the call's task has ended.
    pub fn is_finished(&self) -> bool {
        self.task.0.is_finished()
    }
}

#[derive(Debug)]
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Why a call's task stopped early.
enum Halt {
    /// The call failed.
    Failed(CallError),
    /// The caller dropped the stream.
    Gone,
}

impl From<CallError> for Halt {
    fn from(error: CallError) -> Self {
        Self::Failed(error)
    }
}

/// The sending side of the event queue, with whether output has been delivered.
struct Out {
    tx: mpsc::Sender<Result<Event, CallError>>,
    output: bool,
}

impl Out {
    async fn send(&mut self, event: Event) -> Result<(), Halt> {
        let output = event.is_output();
        self.tx.send(Ok(event)).await.map_err(|_| Halt::Gone)?;
        self.output |= output;
        Ok(())
    }

    /// The error to deliver for `error`, given what has been delivered before it.
    fn settle(&self, error: CallError) -> CallError {
        if !self.output {
            return error;
        }
        match error {
            CallError::BrokeAfterOutput(fault) | CallError::Transport(fault) => CallError::BrokeAfterOutput(fault),
            CallError::Limited(_) | CallError::Unauthorized | CallError::FileGone { .. } | CallError::Invalid { .. } => {
                CallError::BrokeAfterOutput(Fault::Provider)
            }
        }
    }
}

struct Call {
    connector: Arc<dyn Connector>,
    limits: Limits,
    endpoint: Endpoint,
    wire: Arc<dyn WireFormat>,
    credentials: Arc<dyn CredentialSource>,
    request: Arc<Request>,
}

impl Call {
    async fn run(self, runtime: &Handle, out: &mut Out) -> Result<(), Halt> {
        let mut body = Vec::new();
        let mut head = self.wire.encode(&self.request, &mut body)?;
        let token = self.credentials.token(self.request.credential).await?;
        self.wire.authorize(&token, &mut head);
        drop(token);

        let mut builder = hyper::Request::builder().method(Method::POST).uri(head.path.as_str()).header(HOST, self.endpoint.authority());
        for (name, value) in &head.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        let request = builder
            .body(Full::new(Bytes::from(body)))
            .map_err(|_| CallError::Invalid { status: None, message: "the encoded request has an invalid path or header".into() })?;

        let io = connect(&*self.connector, self.limits, &self.endpoint).await?;
        let (mut sender, _connection) = start(io, runtime).await?;

        let deadline = Instant::now() + self.limits.first_event.min(LONGEST_WAIT);
        let response = timeout_at(deadline, sender.send_request(request))
            .await
            .map_err(|_| CallError::Transport(Fault::Timeout))?
            .map_err(|e| CallError::Transport(fault_of(&e)))?;
        let status = response.status();
        let headers: Vec<(String, String)> = response
            .headers()
            .iter()
            .map(|(name, value)| (name.as_str().to_owned(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
            .collect();
        let event_stream = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.split(';').next().unwrap_or_default().trim().eq_ignore_ascii_case("text/event-stream"));
        let mut body = response.into_body();

        if !status.is_success() {
            let kept = self.error_body(&mut body, deadline).await;
            let response = Response { status: status.as_u16(), headers: &headers, body: &kept };
            for reading in self.wire.readings(&response) {
                out.send(Event::Reading(reading)).await?;
            }
            return Err(Halt::Failed(self.wire.classify(&response)));
        }
        if status != StatusCode::OK || !event_stream {
            return Err(Halt::Failed(CallError::Transport(Fault::Malformed)));
        }
        // Time spent waiting for room in the queue does not count against the first-event deadline.
        let waiting = Instant::now();
        for reading in self.wire.readings(&Response { status: status.as_u16(), headers: &headers, body: &[] }) {
            out.send(Event::Reading(reading)).await?;
        }
        let deadline = deadline.checked_add(waiting.elapsed()).unwrap_or(deadline);
        self.stream(&mut body, deadline, out).await
    }

    /// Reads a refused call's body, up to the limit and the deadline.
    async fn error_body(&self, body: &mut Incoming, deadline: Instant) -> Vec<u8> {
        let mut kept = Vec::new();
        while kept.len() < self.limits.max_error_body {
            let Ok(Some(Ok(frame))) = timeout_at(deadline, body.frame()).await else { break };
            if let Ok(data) = frame.into_data() {
                let room = self.limits.max_error_body - kept.len();
                kept.extend_from_slice(data.get(..room.min(data.len())).unwrap_or_default());
            }
        }
        kept
    }

    async fn stream(&self, body: &mut Incoming, deadline: Instant, out: &mut Out) -> Result<(), Halt> {
        let mut decoder = self.wire.decoder();
        let mut sse = SseDecoder::new(self.limits.max_event);
        let mut events = Vec::new();
        let mut started = false;
        loop {
            let frame = if started { timeout(self.limits.between_events, body.frame()).await } else { timeout_at(deadline, body.frame()).await };
            let frame = match frame {
                Err(_) => return Err(CallError::Transport(Fault::Timeout).into()),
                Ok(None) => break,
                Ok(Some(Err(e))) => return Err(CallError::Transport(fault_of(&e)).into()),
                Ok(Some(Ok(frame))) => frame,
            };
            let Ok(data) = frame.into_data() else { continue };
            // Deliver each complete event before inspecting the remaining bytes, so the
            // events received before a failure do not depend on HTTP frame boundaries.
            let mut chunk = data.as_ref();
            while let Some(sse_event) = sse.next_event(&mut chunk).map_err(|_| CallError::Transport(Fault::Malformed))? {
                started = true;
                let decoded = decoder.decode(&sse_event, &mut events);
                sse.recycle_event(sse_event);
                for event in events.drain(..) {
                    let stop = matches!(event, Event::Stop(_));
                    // A stop decoded with an error is not sent: the call ends with the error.
                    if stop && decoded.is_err() {
                        continue;
                    }
                    out.send(event).await?;
                    if stop {
                        return Ok(());
                    }
                }
                decoded?;
            }
        }
        sse.finish();
        Err(CallError::Transport(Fault::Closed).into())
    }
}

/// Opens a connection to `endpoint` within [`Limits::connect`].
async fn connect(connector: &dyn Connector, limits: Limits, endpoint: &Endpoint) -> Result<Box<dyn Io>, CallError> {
    timeout(limits.connect, connector.connect(endpoint)).await.map_err(|_| CallError::Transport(Fault::Timeout))?.map_err(CallError::Transport)
}

/// Makes an HTTP/1.1 session over `io`, whose connection task runs on `runtime` until the returned
/// guard is dropped.
async fn start<B>(io: impl Io, runtime: &Handle) -> Result<(hyper::client::conn::http1::SendRequest<B>, AbortOnDrop), CallError>
where
    B: hyper::body::Body + Send + 'static,
    B::Data: Send,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let (sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(io)).await.map_err(|e| CallError::Transport(fault_of(&e)))?;
    let guard = AbortOnDrop(runtime.spawn(async move {
        // The request's task reads every failure from the request and the body.
        let _ = connection.await;
    }));
    Ok((sender, guard))
}

/// The fault for an error from `hyper`.
fn fault_of(error: &hyper::Error) -> Fault {
    if error.is_timeout() {
        Fault::Timeout
    } else if error.is_parse() || error.is_parse_status() {
        Fault::Malformed
    } else {
        Fault::Closed
    }
}
