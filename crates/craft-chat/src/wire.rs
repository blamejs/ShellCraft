//! [`WireFormat`]: what a provider adapter does, with no I/O.
//!
//! An adapter encodes a [`Request`] for its provider, decodes the provider's server-sent events
//! into [`Event`]s, and turns a refused call into a [`CallError`]. A transport, such as the one in
//! this crate's `http` feature, sends the bytes and reads the reply.
//!
//! A request that is not a streamed call, such as uploading or deleting a file, is built by the
//! adapter as a [`Method`] and a [`Head`], with a [`Form`](crate::Form) when it carries one. The
//! transport adds the credential with [`WireFormat::authorize`] and turns a refusal into an error
//! with [`WireFormat::classify`], as it does for a call.

use crate::credential::Token;
use crate::error::CallError;
use crate::event::Event;
use crate::reading::Reading;
use crate::request::Request;
use crate::sse::SseEvent;

/// The method of a request that is not a streamed call. Streamed calls are always `POST`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Method {
    /// `POST`.
    Post,
    /// `DELETE`.
    Delete,
}

/// The path and headers of an encoded request. The body is written separately.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Head {
    /// The request path, with its query, starting with `/`.
    pub path: String,
    /// The headers, as name and value. The transport adds `host` and `content-length`.
    pub headers: Vec<(String, String)>,
}

/// A response the transport received: its status, its headers and, for a refused call, its
/// body, cut at the transport's limit.
#[derive(Clone, Copy, Debug)]
pub struct Response<'a> {
    /// The HTTP status.
    pub status: u16,
    /// The headers, as name in lowercase and value.
    pub headers: &'a [(String, String)],
    /// The body of a refused call. Empty for a streamed reply, whose body goes to the decoder.
    pub body: &'a [u8],
}

impl Response<'_> {
    /// The value of the first header named `name`, compared without case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// Decodes the events of one streamed reply. Each call gets its own decoder, so a decoder may
/// keep state between events, such as the tool call a delta belongs to.
pub trait StreamDecoder: Send {
    /// Decodes one server-sent event and appends the events it yields to `out`. An error ends the
    /// call: the provider reported a failure, or the event cannot be decoded. Events appended
    /// before the error are delivered before it, except a stop, which is dropped.
    fn decode(&mut self, event: &SseEvent, out: &mut Vec<Event>) -> Result<(), CallError>;
}

/// One provider's wire format.
pub trait WireFormat: Send + Sync {
    /// Encodes `request` into `body`, which the caller clears first, and returns the path and
    /// headers. It writes no credential: [`WireFormat::authorize`] does that.
    fn encode(&self, request: &Request, body: &mut Vec<u8>) -> Result<Head, CallError>;

    /// Adds the headers that carry `token` to `head`.
    fn authorize(&self, token: &Token, head: &mut Head);

    /// A decoder for one streamed reply.
    fn decoder(&self) -> Box<dyn StreamDecoder>;

    /// The error for a response whose status is not a success.
    fn classify(&self, response: &Response<'_>) -> CallError;

    /// The limit readings carried by a response's headers, read when the response arrives. The
    /// default reads none.
    fn readings(&self, response: &Response<'_>) -> Vec<Reading> {
        let _ = response;
        Vec::new()
    }
}
