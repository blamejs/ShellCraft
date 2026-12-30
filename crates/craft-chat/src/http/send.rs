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
//! - While the request is being written to the connection, [`Limits::between_events`] limits each
//!   stretch in which the connection takes none of it, counted from the last bytes it took, so a
//!   large file that keeps moving never times out. A TLS connection takes bytes into a buffer of
//!   64 KiB, so it must send about that much within the limit.
//! - Once the whole request has been written, the response head must arrive within
//!   [`Limits::first_event`], counted from when the last bytes were written.
//! - A 2xx reply that arrives before the whole request has been written is read while the rest is
//!   written, and held until then. Only the limit on writing applies in that time.
//! - After that, each wait for more of the reply's body is limited by [`Limits::between_events`].
//!
//! # Errors
//!
//! A reply with a status other than 2xx goes to [`WireFormat::classify`] without waiting for the
//! rest of the request to be written. Its body is cut at [`Limits::max_error_body`], and the
//! request does not wait for more of it than that. When the connection ends before the whole
//! request has been written, a 2xx reply fails with [`Fault::Closed`], or with the file's error
//! when that ended it. A 2xx reply longer than [`Limits::max_reply`] fails with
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
use std::io::IoSlice;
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
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::oneshot;
use tokio::time::{Instant, timeout};

use super::{AbortOnDrop, Connector, Endpoint, HttpTransport, Io, LONGEST_WAIT, Limits, connect, fault_of, start};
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
                progress.give_last();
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

        let io = connect(&*self.connector, self.limits, &self.endpoint).await?;
        let (tx, rx) = oneshot::channel();
        let mut written = Written { rx, all: None };
        let (mut sender, _connection) = start(Watched { io, progress: Arc::clone(&progress), written: Some(tx) }, runtime).await?;
        // The first wait runs from now, after the connection is open.
        progress.touch();
        let mut sending = pin!(sender.send_request(request));
        let response = match wait(|cx, _| sending.as_mut().poll(cx), &mut written, &progress, self.limits).await? {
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
            let kept = read_prefix(&mut body, self.limits.max_error_body, self.limits.between_events).await;
            return Err(self.wire.classify(&Response { status: status.as_u16(), headers: &headers, body: &kept }));
        }
        // The provider may answer before it has the whole request. Returning drops the connection,
        // which would cut off the rest, so the reply counts only once everything is written.
        let mut reply = ReplyBody { body, kept: Vec::new(), limit: self.limits.max_reply, ended: false };
        if let Err(error) = wait(|cx, all| reply.poll_until(all, cx), &mut written, &progress, self.limits).await? {
            return Err(failure.get().cloned().unwrap_or(error));
        }
        while !reply.ended {
            timeout(self.limits.between_events, poll_fn(|cx| reply.poll_piece(cx))).await.map_err(|_| CallError::Transport(Fault::Timeout))??;
        }
        Ok(Reply { status: status.as_u16(), headers, body: reply.kept })
    }
}

/// Whether the whole request has been written to the connection.
struct Written {
    rx: oneshot::Receiver<()>,
    /// `None` while the request is being written, then whether all of it was.
    all: Option<bool>,
}

impl Written {
    /// The current `all`. The task is woken when it changes.
    fn poll(&mut self, cx: &mut Context<'_>) -> Option<bool> {
        if self.all.is_none()
            && let Poll::Ready(result) = Pin::new(&mut self.rx).poll(cx)
        {
            self.all = Some(result.is_ok());
        }
        self.all
    }
}

/// Polls `step`, such as the wait for the response head, while the request is written and after
/// it, under the deadlines in the module docs. `step` is given what [`Written::poll`] returned.
async fn wait<T>(
    mut step: impl FnMut(&mut Context<'_>, Option<bool>) -> Poll<T>,
    written: &mut Written,
    progress: &Progress,
    limits: Limits,
) -> Result<T, CallError> {
    // Both are cut to `LONGEST_WAIT` so that adding them to a time cannot overflow.
    let idle = |done: bool| if done { limits.first_event } else { limits.between_events }.min(LONGEST_WAIT);
    let mut seen = progress.mark();
    let mut timer = pin!(tokio::time::sleep_until(progress.moved_at() + idle(seen.1)));
    poll_fn(|cx| {
        let writing = written.all.is_none();
        let all = written.poll(cx);
        if let Poll::Ready(output) = step(cx, all) {
            return Poll::Ready(Ok(output));
        }
        // The limit for the response head runs from the last write, not from when the timer for
        // writing would fire.
        if writing && all.is_some() {
            seen = progress.mark();
            timer.as_mut().reset(progress.moved_at() + idle(seen.1));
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

/// A 2xx reply's body as it is read, kept whole up to `limit` bytes.
struct ReplyBody {
    body: Incoming,
    kept: Vec<u8>,
    limit: usize,
    ended: bool,
}

impl ReplyBody {
    /// Reads one piece, or sets `ended`. The error is [`Fault::Malformed`] when the body is longer
    /// than the limit, and the connection's fault when it breaks.
    fn poll_piece(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), CallError>> {
        match ready!(hyper::body::Body::poll_frame(Pin::new(&mut self.body), cx)) {
            None => self.ended = true,
            Some(Err(e)) => return Poll::Ready(Err(CallError::Transport(fault_of(&e)))),
            Some(Ok(frame)) => {
                if let Ok(data) = frame.into_data() {
                    if data.len() > self.limit.saturating_sub(self.kept.len()) {
                        return Poll::Ready(Err(CallError::Transport(Fault::Malformed)));
                    }
                    self.kept.extend_from_slice(&data);
                }
            }
        }
        Poll::Ready(Ok(()))
    }

    /// Reads what arrives until `all` says that the whole request has been written. Reading
    /// meanwhile lets a provider that is blocked on its reply go on to read the request. The error
    /// is that of [`ReplyBody::poll_piece`], or [`Fault::Closed`] when the connection ended first.
    fn poll_until(&mut self, all: Option<bool>, cx: &mut Context<'_>) -> Poll<Result<(), CallError>> {
        match all {
            Some(true) => return Poll::Ready(Ok(())),
            Some(false) => return Poll::Ready(Err(CallError::Transport(Fault::Closed))),
            None => {}
        }
        while !self.ended {
            ready!(self.poll_piece(cx))?;
        }
        Poll::Pending
    }
}

/// Reads the first `limit` bytes of a refusal's body, or what arrives of them before the body
/// ends, breaks or stays silent for `between`. It waits for nothing past them.
async fn read_prefix(body: &mut Incoming, limit: usize, between: Duration) -> Vec<u8> {
    let mut kept = Vec::new();
    while kept.len() < limit {
        let Ok(Some(Ok(frame))) = timeout(between, body.frame()).await else { break };
        let Ok(data) = frame.into_data() else { continue };
        let room = limit.saturating_sub(kept.len());
        kept.extend_from_slice(data.get(..room.min(data.len())).unwrap_or_default());
    }
    kept
}

/// The connection's byte stream, which records what is written to it and reports when that is the
/// whole request.
///
/// `hyper` flushes the stream only when it holds no more unwritten bytes of its own. The first
/// flush that completes after bytes were written and the body gave its last piece therefore means
/// that every byte is out; one before any write only means that `hyper` has no request yet. When
/// the connection ends first, the sender is dropped unused.
struct Watched {
    io: Box<dyn Io>,
    progress: Arc<Progress>,
    written: Option<oneshot::Sender<()>>,
}

impl AsyncRead for Watched {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl AsyncWrite for Watched {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        let taken = ready!(Pin::new(&mut self.io).poll_write(cx, buf))?;
        self.progress.add(taken);
        Poll::Ready(Ok(taken))
    }

    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[IoSlice<'_>]) -> Poll<std::io::Result<usize>> {
        let taken = ready!(Pin::new(&mut self.io).poll_write_vectored(cx, bufs))?;
        self.progress.add(taken);
        Poll::Ready(Ok(taken))
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        ready!(Pin::new(&mut self.io).poll_flush(cx))?;
        if self.progress.gave_last()
            && self.progress.mark().0 > 0
            && let Some(written) = self.written.take()
        {
            self.progress.finish();
            // The request may already have failed; there is no one left to tell.
            let _ = written.send(());
        }
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

/// How far the request has been written: the bytes the connection took, whether that is all of
/// them, and when either last changed.
#[derive(Debug)]
struct Progress {
    start: Instant,
    /// Nanoseconds from `start` to the last change. It is written before `sent` and `done`, so a
    /// reader that sees a change also sees its time.
    moved: AtomicU64,
    sent: AtomicU64,
    done: AtomicBool,
    /// Whether the body has given its last piece to `hyper`, which may not have written it yet.
    last: AtomicBool,
}

impl Progress {
    fn new() -> Self {
        Self { start: Instant::now(), moved: AtomicU64::new(0), sent: AtomicU64::new(0), done: AtomicBool::new(false), last: AtomicBool::new(false) }
    }

    fn give_last(&self) {
        self.last.store(true, Ordering::Release);
    }

    fn gave_last(&self) -> bool {
        self.last.load(Ordering::Acquire)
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
        let piece_len = usize::try_from(file_len).unwrap_or(PIECE).min(PIECE);
        Self {
            head: Some(Bytes::from(framed.head)),
            file,
            left: file_len,
            ended: false,
            tail: Some(Bytes::from(framed.tail)),
            size,
            piece: vec![0; piece_len].into_boxed_slice(),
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
            return Poll::Ready(Some(Ok(Frame::data(Bytes::copy_from_slice(filled)))));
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
            this.progress.give_last();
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
