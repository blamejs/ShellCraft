//! [`Provider`] and [`EventStream`]: sending a call and reading its reply.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use crate::error::CallError;
use crate::event::Event;
use crate::request::Request;

/// The reply to one call, as it arrives.
///
/// It yields the reply's events in order. A complete reply ends with [`Event::Stop`] followed by
/// the end of the stream. A failed call ends with one error, which says whether any output had
/// been delivered before it (see [`CallError::refused_before_output`]). Dropping the stream
/// cancels the call.
pub trait EventStream: Send + Unpin {
    /// Polls for the next event. `Ready(None)` means the stream has ended.
    fn poll_event(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Event, CallError>>>;
}

/// Extension methods for an [`EventStream`].
pub trait EventStreamExt: EventStream {
    /// The next event, or `None` when the stream has ended.
    fn next_event(&mut self) -> NextEvent<'_, Self> {
        NextEvent { stream: self }
    }
}

impl<S: EventStream + ?Sized> EventStreamExt for S {}

impl EventStream for Box<dyn EventStream> {
    fn poll_event(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Event, CallError>>> {
        (**self).poll_event(cx)
    }
}

/// The future returned by [`EventStreamExt::next_event`].
#[derive(Debug)]
pub struct NextEvent<'a, S: ?Sized> {
    stream: &'a mut S,
}

impl<S: EventStream + ?Sized> Future for NextEvent<'_, S> {
    type Output = Option<Result<Event, CallError>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.stream.poll_event(cx)
    }
}

/// Sends model calls to one provider.
pub trait Provider: Send + Sync {
    /// Starts `request` and returns its reply. Every failure, from the credential to the last
    /// event, arrives as the stream's error.
    fn call(&self, request: Arc<Request>) -> Box<dyn EventStream>;
}
