//! [`HttpTransport::send`]: one request that is not a streamed call, such as a file upload.
//!
//! # Threads
//!
//! Each request runs as one task on the transport's runtime, plus one task that drives its
//! connection and reads the form's file. Dropping the future returned by `send` stops both and
//! closes the connection.
//!
//! # Deadlines
//!
//! - [`Limits::connect`] covers the TCP connection and the TLS handshake.
//! - While the body is being sent, [`Limits::between_events`] limits each stretch in which the
//!   connection takes none of it, counted from the last piece it took, so a large file that keeps
//!   moving never times out.
//! - Once the whole body has been sent, the response head must arrive within
//!   [`Limits::first_event`], counted from when the last piece was taken. The transport sees that
//!   the body is complete when the `between_events` timer fires, so with a `first_event` shorter
//!   than `between_events` this wait can last up to `between_events`.
//! - Each wait for more of the reply's body is limited by [`Limits::between_events`].
//!
//! # Errors
//!
//! A reply with a status other than 2xx goes to [`WireFormat::classify`], with its body cut at
//! [`Limits::max_error_body`]. A 2xx reply longer than [`Limits::max_reply`] fails with
//! [`Fault::Malformed`]. A file that ends before the form's stated length, holds more than it,
//! or cannot be read fails with [`CallError::Invalid`] and no status.
//!
//! # Cost
//!
//! One connection per request, one buffer of 64 KiB for the file, and one copy of each piece
//! read into the frame sent. The reply is kept whole, up to its limit.

use std::collections::hash_map::RandomState;
use std::convert::Infallible;
use std::future::{Future, poll_fn};
use std::hash::BuildHasher as _;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt as _, Full};
use hyper::body::{Frame, Incoming, SizeHint};
use hyper::header::{CONTENT_LENGTH, CONTENT_TYPE, HOST};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::oneshot;
use tokio::time::{Instant, timeout};

use super::{AbortOnDrop, Connector, Endpoint, HttpTransport, LONGEST_WAIT, Limits, fault_of, open};
use crate::credential::{CredentialHandle, CredentialSource};
use crate::error::{CallError, Fault};
use crate::form::{Form, Framed};
use crate::wire::{Head, Method, Response, WireFormat};

/// The size of each piece read from a form's file.
const PIECE: usize = 64 << 10;

/// The body of a request sent with [`HttpTransport::send`].
pub enum Body {
    /// No body.
    Empty,
    /// A `multipart/form-data` body whose file part's bytes come from `file`, read as the
    /// connection takes them. `file` must yield exactly [`Form::file_len`] bytes.
    Form {
        /// The fields and the description of the file part.
        form: Form,
        /// The file's bytes.
        file: Box<dyn AsyncRead + Send + Unpin>,
    },
}

impl std::fmt::Debug for Body {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("Empty"),
            Self::Form { form, .. } => f.debug_struct("Form").field("form", form).finish_non_exhaustive(),
        }
    }
}

/// A 2xx reply to a request sent with [`HttpTransport::send`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    /// The status, from 200 to 299.
    pub fn status(&self) -> u16 {
        self.status
    }

    /// The reply as the adapter reads it: status, headers with names in lowercase, and the whole
    /// body.
    pub fn response(&self) -> Response<'_> {
        Response { status: self.status, headers: &self.headers, body: &self.body }
    }
}

impl HttpTransport {
    /// Sends one request to `endpoint`: `method` to `head`'s path with its headers, the token
    /// `credentials` gives for `credential` added by `wire`, and `body`. Returns the reply when
    /// its status is 2xx, and otherwise the error `wire` makes of it.
    ///
    /// A [`Body::Form`] gets a boundary that is new for each request, and the transport writes
    /// its `content-type` and `content-length`.
    pub async fn send(
        &self,
        endpoint: Endpoint,
        wire: Arc<dyn WireFormat>,
        credentials: Arc<dyn CredentialSource>,
        credential: CredentialHandle,
        method: Method,
        head: Head,
        body: Body,
    ) -> Result<Reply, CallError> {
        let (tx, rx) = oneshot::channel();
        let exchange = Exchange { connector: Arc::clone(&self.connector), limits: self.limits, endpoint, wire, credentials, credential };
        let runtime = self.runtime.clone();
        let _task = AbortOnDrop(self.runtime.spawn(async move {
            // The caller may have stopped waiting; there is no one left to tell.
            let _ = tx.send(exchange.run(&runtime, method, head, body).await);
        }));
        rx.await.unwrap_or(Err(CallError::Transport(Fault::Closed)))
    }
}

struct Exchange {
    connector: Arc<dyn Connector>,
    limits: Limits,
    endpoint: Endpoint,
    wire: Arc<dyn WireFormat>,
    credentials: Arc<dyn CredentialSource>,
    credential: CredentialHandle,
}

impl Exchange {
    async fn run(self, runtime: &tokio::runtime::Handle, method: Method, mut head: Head, body: Body) -> Result<Reply, CallError> {
        let progress = Arc::new(Progress::new());
        let failure = Arc::new(OnceLock::new());
        let mut builder = hyper::Request::builder()
            .method(match method {
                Method::Post => hyper::Method::POST,
                Method::Delete => hyper::Method::DELETE,
            })
            .header(HOST, self.endpoint.authority());
        let body: UnsyncBoxBody<Bytes, std::io::Error> = match body {
            Body::Empty => {
                progress.finish();
                Full::new(Bytes::new()).map_err(|never: Infallible| -> std::io::Error { match never {} }).boxed_unsync()
            }
            Body::Form { form, file } => {
                let boundary = boundary();
                let framed = form.frame(&boundary)?;
                let size = framed.body_len(form.file_len()).ok_or_else(|| invalid("the form is too large to send"))?;
                builder = builder.header(CONTENT_TYPE, Form::content_type(&boundary)).header(CONTENT_LENGTH, size);
                FormBody::new(framed, form.file_len(), file, size, Arc::clone(&progress), Arc::clone(&failure)).boxed_unsync()
            }
        };

        let token = self.credentials.token(self.credential).await?;
        self.wire.authorize(&token, &mut head);
        drop(token);
        builder = builder.uri(head.path.as_str());
        for (name, value) in &head.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        let request = builder.body(body).map_err(|_| invalid("the encoded request has an invalid path or header"))?;

        let (mut sender, _connection) = open(&*self.connector, self.limits, &self.endpoint, runtime).await?;
        let response = match wait(sender.send_request(request), &progress, self.limits).await? {
            Ok(response) => response,
            // A failure the body recorded, such as a short file, explains the broken request.
            Err(e) => return Err(failure.get().cloned().unwrap_or(CallError::Transport(fault_of(&e)))),
        };
        let status = response.status();
        let headers: Vec<(String, String)> = response
            .headers()
            .iter()
            .map(|(name, value)| (name.as_str().to_owned(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
            .collect();
        let mut body = response.into_body();

        if !status.is_success() {
            let (kept, _) = read(&mut body, self.limits.max_error_body, self.limits.between_events).await;
            return Err(self.wire.classify(&Response { status: status.as_u16(), headers: &headers, body: &kept }));
        }
        match read(&mut body, self.limits.max_reply, self.limits.between_events).await {
            (body, Ok(())) => Ok(Reply { status: status.as_u16(), headers, body }),
            (_, Err(error)) => Err(error),
        }
    }
}

/// Waits for `future` while the body is sent and then for the response head, under the deadlines
/// in the module docs.
async fn wait<F: Future>(future: F, progress: &Progress, limits: Limits) -> Result<F::Output, CallError> {
    // Both are cut to `LONGEST_WAIT` so that adding them to a time cannot overflow.
    let idle = |done: bool| if done { limits.first_event } else { limits.between_events }.min(LONGEST_WAIT);
    let mut future = pin!(future);
    // The first wait runs from now, after the connection is open.
    progress.touch();
    let mut seen = progress.mark();
    let mut timer = pin!(tokio::time::sleep_until(progress.moved_at() + idle(seen.1)));
    poll_fn(|cx| {
        if let Poll::Ready(output) = future.as_mut().poll(cx) {
            return Poll::Ready(Ok(output));
        }
        loop {
            ready!(timer.as_mut().poll(cx));
            let now = progress.mark();
            if now == seen {
                return Poll::Ready(Err(CallError::Transport(Fault::Timeout)));
            }
            // Each wait runs from the last change, not from when this timer noticed it.
            seen = now;
            timer.as_mut().reset(progress.moved_at() + idle(now.1));
        }
    })
    .await
}

/// Reads a reply's body up to `limit` bytes, with `between` as the deadline for each piece. The
/// error is [`Fault::Malformed`] when the body is longer than `limit`, and the connection's fault
/// when it breaks; the bytes read before either are returned with it.
async fn read(body: &mut Incoming, limit: usize, between: Duration) -> (Vec<u8>, Result<(), CallError>) {
    let mut kept = Vec::new();
    loop {
        let frame = match timeout(between, body.frame()).await {
            Err(_) => return (kept, Err(CallError::Transport(Fault::Timeout))),
            Ok(None) => return (kept, Ok(())),
            Ok(Some(Err(e))) => return (kept, Err(CallError::Transport(fault_of(&e)))),
            Ok(Some(Ok(frame))) => frame,
        };
        let Ok(data) = frame.into_data() else { continue };
        let room = limit.saturating_sub(kept.len());
        kept.extend_from_slice(data.get(..room.min(data.len())).unwrap_or_default());
        if data.len() > room {
            return (kept, Err(CallError::Transport(Fault::Malformed)));
        }
    }
}

/// How far the body has been sent: bytes handed to the connection, whether it is complete, and
/// when either last changed.
#[derive(Debug)]
struct Progress {
    start: Instant,
    /// Nanoseconds from `start` to the last change. It is written before `sent` and `done`, so a
    /// reader that sees a change also sees its time.
    moved: AtomicU64,
    sent: AtomicU64,
    done: AtomicBool,
}

impl Progress {
    fn new() -> Self {
        Self { start: Instant::now(), moved: AtomicU64::new(0), sent: AtomicU64::new(0), done: AtomicBool::new(false) }
    }

    fn mark(&self) -> (u64, bool) {
        (self.sent.load(Ordering::Acquire), self.done.load(Ordering::Acquire))
    }

    /// When the progress last changed: at or after the change that [`Progress::mark`] last read.
    fn moved_at(&self) -> Instant {
        self.start + Duration::from_nanos(self.moved.load(Ordering::Relaxed))
    }

    fn add(&self, bytes: usize) {
        self.touch();
        self.sent.fetch_add(u64::try_from(bytes).unwrap_or(u64::MAX), Ordering::Release);
    }

    fn finish(&self) {
        self.touch();
        self.done.store(true, Ordering::Release);
    }

    fn touch(&self) {
        let nanos = u64::try_from(self.start.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.moved.fetch_max(nanos, Ordering::Relaxed);
    }
}

/// A form's body: the head, the file read in pieces, then the tail.
struct FormBody {
    head: Option<Bytes>,
    file: Box<dyn AsyncRead + Send + Unpin>,
    left: u64,
    ended: bool,
    tail: Option<Bytes>,
    size: u64,
    piece: Box<[u8]>,
    progress: Arc<Progress>,
    failure: Arc<OnceLock<CallError>>,
}

impl FormBody {
    fn new(
        framed: Framed,
        file_len: u64,
        file: Box<dyn AsyncRead + Send + Unpin>,
        size: u64,
        progress: Arc<Progress>,
        failure: Arc<OnceLock<CallError>>,
    ) -> Self {
        Self {
            head: Some(Bytes::from(framed.head)),
            file,
            left: file_len,
            ended: false,
            tail: Some(Bytes::from(framed.tail)),
            size,
            piece: vec![0; PIECE].into_boxed_slice(),
            progress,
            failure,
        }
    }
}

/// Records `message` as the request's failure and ends the body with an error.
fn fail(failure: &OnceLock<CallError>, message: &str) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
    let _ = failure.set(invalid(message));
    Poll::Ready(Some(Err(std::io::Error::other(message.to_owned()))))
}

impl hyper::body::Body for FormBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
        let this = &mut *self;
        if let Some(head) = this.head.take() {
            this.progress.add(head.len());
            return Poll::Ready(Some(Ok(Frame::data(head))));
        }
        if this.left > 0 {
            let want = usize::try_from(this.left).unwrap_or(usize::MAX).min(this.piece.len());
            let mut read = ReadBuf::new(this.piece.get_mut(..want).unwrap_or_default());
            if ready!(Pin::new(&mut this.file).poll_read(cx, &mut read)).is_err() {
                return fail(&this.failure, "the file could not be read");
            }
            let filled = read.filled();
            if filled.is_empty() {
                return fail(&this.failure, "the file ended before its stated length");
            }
            this.left = this.left.saturating_sub(u64::try_from(filled.len()).unwrap_or(u64::MAX));
            let piece = Bytes::copy_from_slice(filled);
            this.progress.add(piece.len());
            return Poll::Ready(Some(Ok(Frame::data(piece))));
        }
        if !this.ended {
            let mut one = [0u8; 1];
            let mut read = ReadBuf::new(&mut one);
            if ready!(Pin::new(&mut this.file).poll_read(cx, &mut read)).is_err() {
                return fail(&this.failure, "the file could not be read");
            }
            if !read.filled().is_empty() {
                return fail(&this.failure, "the file is longer than its stated length");
            }
            this.ended = true;
        }
        if let Some(tail) = this.tail.take() {
            this.progress.add(tail.len());
            this.progress.finish();
            return Poll::Ready(Some(Ok(Frame::data(tail))));
        }
        Poll::Ready(None)
    }

    fn is_end_stream(&self) -> bool {
        self.head.is_none() && self.left == 0 && self.ended && self.tail.is_none()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.size)
    }
}

/// A boundary that is new for each request and that a file's author cannot predict, so a file
/// cannot be written to hold it. `RandomState` keys come from a seed that the standard library
/// takes from the operating system's random source once per thread.
fn boundary() -> String {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let n = COUNT.fetch_add(1, Ordering::Relaxed);
    let a = RandomState::new().hash_one(n);
    let b = RandomState::new().hash_one((n, a));
    format!("craft-chat-{a:016x}{b:016x}")
}

fn invalid(message: &str) -> CallError {
    CallError::Invalid { status: None, message: message.to_owned() }
}
