//! [`CallError`]: why a model call failed, in terms the accounts layer acts on.
//!
//! Each adapter turns its provider's responses into these errors. Every error except
//! [`CallError::BrokeAfterOutput`] and [`CallError::Invalid`] means the provider refused the call
//! before it sent any output, so the same request can be sent again, on the same account or
//! another one.

use std::fmt;
use std::time::Duration;

use crate::meter::MeterId;
use crate::time::ServerTime;

/// How long a limit lasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LimitKind {
    /// A short limit that ends after the provider's retry delay. It names no meter.
    Brief,
    /// A limit that lasts until a meter, or the whole account, refills.
    Lasting,
    /// A refusal the adapter cannot attribute to the account, such as a limit shared by every
    /// account of the provider. It marks no account.
    Unattributed,
}

/// A call refused because a limit was reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limit {
    kind: LimitKind,
    meters: Vec<MeterId>,
    reset: Option<ServerTime>,
    retry_after: Option<Duration>,
}

impl Limit {
    /// A brief limit that ends `retry_after` after the refusal.
    pub fn brief(retry_after: Duration) -> Self {
        Self { kind: LimitKind::Brief, meters: Vec::new(), reset: None, retry_after: Some(retry_after) }
    }

    /// A lasting limit on `meters`, or on the whole account when `meters` is empty, that ends at
    /// `reset` when the provider gave one, else `retry_after` after the refusal. A meter named
    /// more than once is kept once.
    pub fn lasting(mut meters: Vec<MeterId>, reset: Option<ServerTime>, retry_after: Option<Duration>) -> Self {
        meters.sort_unstable();
        meters.dedup();
        Self { kind: LimitKind::Lasting, meters, reset, retry_after }
    }

    /// A refusal that marks no account, with the provider's retry delay when it gave one.
    pub fn unattributed(retry_after: Option<Duration>) -> Self {
        Self { kind: LimitKind::Unattributed, meters: Vec::new(), reset: None, retry_after }
    }

    /// How long the limit lasts.
    pub fn kind(&self) -> LimitKind {
        self.kind
    }

    /// The meters the limit is on, sorted, each once. Empty when the limit is on the whole
    /// account, and always empty for a brief or unattributed limit.
    pub fn meters(&self) -> &[MeterId] {
        &self.meters
    }

    /// When the provider said the limit resets, in server time.
    pub fn reset(&self) -> Option<ServerTime> {
        self.reset
    }

    /// How long the provider said to wait before sending again.
    pub fn retry_after(&self) -> Option<Duration> {
        self.retry_after
    }

    /// When the account can be tried again, for a refusal received at `now` in server time.
    ///
    /// That is the reset when it is after `now`, else `now` plus the retry delay rounded up to a
    /// whole millisecond. Returns `None` for an unattributed limit, which marks no account, and
    /// when neither time is known or the time does not fit.
    pub fn ends_at(&self, now: ServerTime) -> Option<ServerTime> {
        if self.kind == LimitKind::Unattributed {
            return None;
        }
        match self.reset {
            Some(reset) if reset > now => Some(reset),
            _ => self.retry_after.and_then(|wait| now.checked_add(wait)),
        }
    }
}

/// Why a connection failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fault {
    /// The connection could not be made.
    Connect,
    /// The TLS handshake failed.
    Tls,
    /// An idle or response deadline passed.
    Timeout,
    /// The connection closed before the response was complete.
    Closed,
    /// The response could not be decoded.
    Malformed,
    /// The provider sent an error in place of the rest of the response.
    Provider,
}

/// Why a model call failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallError {
    /// A limit was reached before any output.
    Limited(Limit),
    /// The provider rejected the credential before any output.
    Unauthorized,
    /// The request names an uploaded file that the provider no longer has.
    FileGone {
        /// The provider's id for the file.
        file: String,
    },
    /// The connection failed before any output.
    Transport(Fault),
    /// The call failed after the provider had sent output. The partial reply is kept; the call
    /// is not sent again.
    BrokeAfterOutput(Fault),
    /// The provider rejected the request itself. Nothing is retried.
    Invalid {
        /// The HTTP status, when the refusal had one.
        status: Option<u16>,
        /// The provider's explanation. The adapter removes credentials and other secrets from it
        /// before building the error.
        message: String,
    },
}

impl CallError {
    /// True when the provider refused the call before any output, so the same request may be
    /// sent again.
    pub fn refused_before_output(&self) -> bool {
        match self {
            Self::Limited(_) | Self::Unauthorized | Self::FileGone { .. } | Self::Transport(_) => true,
            Self::BrokeAfterOutput(_) | Self::Invalid { .. } => false,
        }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connect => "the connection could not be made",
            Self::Tls => "the TLS handshake failed",
            Self::Timeout => "a deadline passed",
            Self::Closed => "the connection closed early",
            Self::Malformed => "the response could not be decoded",
            Self::Provider => "the provider sent an error",
        })
    }
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Limited(limit) => match limit.kind {
                LimitKind::Brief => f.write_str("the call was refused by a brief limit"),
                LimitKind::Lasting => f.write_str("the call was refused by a limit"),
                LimitKind::Unattributed => f.write_str("the call was refused by a limit not tied to the account"),
            },
            Self::Unauthorized => f.write_str("the provider rejected the credential"),
            Self::FileGone { file } => write!(f, "the provider no longer has the file {file}"),
            Self::Transport(fault) => write!(f, "the call failed before any output: {fault}"),
            Self::BrokeAfterOutput(fault) => write!(f, "the call failed after output began: {fault}"),
            Self::Invalid { status: Some(status), message } => write!(f, "the provider rejected the request ({status}): {message}"),
            Self::Invalid { status: None, message } => write!(f, "the provider rejected the request: {message}"),
        }
    }
}

impl std::error::Error for CallError {}
