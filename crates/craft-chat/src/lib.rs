//! A provider-neutral model for chat calls to hosted language models, and an HTTP transport for
//! them.
//!
//! Without features, this crate holds the types that every provider adapter, the accounts layer
//! and the UI share, with no I/O and no async runtime. It builds for `wasm32-unknown-unknown`.
//!
//! | Module | Types |
//! |--------|-------|
//! | [`time`] | [`ServerTime`]: a time on the provider's clock |
//! | [`usage`] | [`TokenUsage`]: the tokens one call used |
//! | [`meter`] | [`MeterId`] and [`Shape`]: one limit a provider counts against |
//! | [`left`] | [`Left`] and [`Shown`]: what is left of a meter, in basis points |
//! | [`reading`] | [`Reading`], [`Reported`], [`Refill`]: one report of a meter's state |
//! | [`error`] | [`CallError`] and [`Limit`]: why a call failed |
//! | [`request`] | [`Request`] and its parts: one call in provider-neutral terms |
//! | [`event`] | [`Event`] and [`StopReason`]: one piece of a streamed reply |
//! | [`credential`] | [`CredentialHandle`], [`Token`] and [`CredentialSource`]: the credential a call is sent with |
//! | [`sse`] | [`SseDecoder`]: server-sent events from bytes as they arrive |
//! | [`wire`] | [`WireFormat`], [`StreamDecoder`] and [`Method`]: what a provider adapter does, with no I/O |
//! | [`form`] | [`Form`]: a `multipart/form-data` body of text fields and one file, written around the file's bytes |
//! | [`provider`] | [`Provider`] and [`EventStream`]: sending a call and reading its reply |
//!
//! Every figure is kept as what is left, rounded down, so a meter is never shown with more left
//! than the provider reported. Times are the provider's server times, so a device with a wrong
//! clock still reads a reset correctly once the caller applies its clock offset.
//!
//! # Features
//!
//! - `http`: `http::HttpTransport`, which sends calls over HTTP/1.1 with TLS from `rustls` and
//!   streams their replies on a Tokio runtime, and sends other requests, such as a form with a
//!   file read as it is sent, with `HttpTransport::send`.
//! - `testing`: the `scripted` module, with a scripted provider server for tests. It turns on
//!   `http`.

pub mod credential;
pub mod error;
pub mod event;
pub mod form;
pub mod left;
pub mod meter;
pub mod provider;
pub mod reading;
pub mod request;
pub mod sse;
pub mod time;
pub mod usage;
pub mod wire;

#[cfg(feature = "http")]
pub mod http;
#[cfg(feature = "testing")]
pub mod scripted;

pub use credential::{BoxFuture, CredentialHandle, CredentialSource, Token};
pub use error::{CallError, Fault, Limit, LimitKind};
pub use event::{Event, StopReason};
pub use form::{Form, Framed};
pub use left::{Left, Shown};
pub use meter::{MeterId, MeterIdError, Shape};
pub use provider::{EventStream, EventStreamExt, NextEvent, Provider};
pub use reading::{MeterStatus, Reading, ReadingError, ReadingSource, Refill, Reported, ResetBasis};
pub use request::{
    CacheHint, Effort, FileKind, FileRef, FileSource, Message, Opaque, Options, Part, Request, Role, SessionKey, SystemBlock, Thinking, ToolDef,
};
pub use sse::{SseDecoder, SseError, SseEvent};
pub use time::ServerTime;
pub use usage::TokenUsage;
pub use wire::{Head, Method, Response, StreamDecoder, WireFormat};
