//! [`Reading`]: one report of a meter's state, from a call response, a limit error or a usage
//! feed.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::left::Left;
use crate::meter::{MeterId, Shape};
use crate::time::{ServerTime, ceil_millis};

/// A meter's use, in the form the provider reported it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reported {
    /// The share of the meter used, in percent. It can be above 100.
    UsedPercent(f64),
    /// Units that remain of a limit, for example tokens or requests.
    Remaining {
        /// Units that remain.
        remaining: u64,
        /// The meter's limit, above 0.
        limit: u64,
    },
}

impl Reported {
    /// What is left, rounded down, or `None` when the value cannot be read: a negative, infinite
    /// or NaN percentage, or a limit of 0.
    pub fn left(&self) -> Option<Left> {
        match *self {
            Self::UsedPercent(used) => Left::from_used_percent(used),
            Self::Remaining { remaining, limit } => Left::from_remaining(remaining, limit),
        }
    }
}

/// Where a reset time comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetBasis {
    /// The provider reported it.
    Announced,
    /// The provider says it may change, or the caller derived it from a rule.
    Estimated,
    /// No reset time is known.
    Unknown,
}

/// How a meter refills, with what the reading says about the next refill.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Refill {
    /// A [`Shape::Fixed`] window that refills all at once.
    Reset {
        /// When it resets, in server time. `None` exactly when `basis` is [`ResetBasis::Unknown`].
        at: Option<ServerTime>,
        /// Where `at` comes from.
        basis: ResetBasis,
    },
    /// A [`Shape::Bucket`] that refills continuously.
    Continuous {
        /// How long until it is full again, when the provider reported it. The stored form
        /// rounds it up to a whole millisecond and caps it at `u64::MAX` milliseconds.
        full_in: Option<Duration>,
    },
}

impl Refill {
    /// A fixed window whose reset time the provider reported.
    pub const fn announced(at: ServerTime) -> Self {
        Self::Reset { at: Some(at), basis: ResetBasis::Announced }
    }

    /// A fixed window whose reset time may change, or was derived by the caller.
    pub const fn estimated(at: ServerTime) -> Self {
        Self::Reset { at: Some(at), basis: ResetBasis::Estimated }
    }

    /// A fixed window with no known reset time.
    pub const fn unknown() -> Self {
        Self::Reset { at: None, basis: ResetBasis::Unknown }
    }

    /// The meter's shape.
    pub const fn shape(&self) -> Shape {
        match self {
            Self::Reset { .. } => Shape::Fixed,
            Self::Continuous { .. } => Shape::Bucket,
        }
    }
}

/// The state the provider gave a meter, when it gave one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeterStatus {
    /// Calls are allowed.
    Allowed,
    /// Calls are allowed, and the provider warns that the meter is close to its limit.
    Warning,
    /// Calls are refused until the meter refills.
    Rejected,
}

/// Where a reading came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadingSource {
    /// The headers or body of a successful call's response.
    CallResponse,
    /// The body or headers of a refused call.
    LimitError,
    /// A usage feed that the caller polled.
    UsageFeed,
    /// An update that a usage feed sent without being asked.
    Pushed,
}

/// One report of a meter's state.
///
/// A reading keeps the provider's value as reported, and beside it what is left in basis points,
/// computed once when the reading is made. Deserializing a reading computes that value again from
/// the reported one and ignores any stored copy.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(try_from = "RawReading")]
pub struct Reading {
    meter: MeterId,
    reported: Reported,
    left: Left,
    refill: Refill,
    status: Option<MeterStatus>,
    read_at: ServerTime,
    source: ReadingSource,
}

impl Reading {
    /// A reading of `meter`, taken at `read_at` in server time, with no status.
    pub fn new(meter: MeterId, reported: Reported, refill: Refill, read_at: ServerTime, source: ReadingSource) -> Result<Self, ReadingError> {
        let left = reported.left().ok_or(ReadingError::Value)?;
        if let Refill::Reset { at, basis } = refill
            && at.is_none() != (basis == ResetBasis::Unknown)
        {
            return Err(ReadingError::ResetBasis);
        }
        Ok(Self { meter, reported, left, refill, status: None, read_at, source })
    }

    /// The same reading with the provider's `status` for the meter.
    #[must_use]
    pub fn with_status(self, status: MeterStatus) -> Self {
        Self { status: Some(status), ..self }
    }

    /// The meter read.
    pub fn meter(&self) -> &MeterId {
        &self.meter
    }

    /// The value as the provider reported it.
    pub fn reported(&self) -> Reported {
        self.reported
    }

    /// What is left, rounded down.
    pub fn left(&self) -> Left {
        self.left
    }

    /// How the meter refills.
    pub fn refill(&self) -> Refill {
        self.refill
    }

    /// The meter's shape.
    pub fn shape(&self) -> Shape {
        self.refill.shape()
    }

    /// The provider's status for the meter, when it gave one.
    pub fn status(&self) -> Option<MeterStatus> {
        self.status
    }

    /// When the reading was taken, in server time.
    pub fn read_at(&self) -> ServerTime {
        self.read_at
    }

    /// Where the reading came from.
    pub fn source(&self) -> ReadingSource {
        self.source
    }

    /// When a spent fixed window refills, if the reading shows it spent with a known reset after
    /// the reading was taken. Until then, calls that draw on this meter are refused.
    ///
    /// Returns `None` when something is left, the reset time is unknown or not after
    /// [`Reading::read_at`], or the meter is a bucket. The provider's [`MeterStatus`] does not
    /// change the result: a [`MeterStatus::Rejected`] reading with something left returns `None`.
    pub fn spent_until(&self) -> Option<ServerTime> {
        match self.refill {
            Refill::Reset { at: Some(at), .. } if self.left.is_empty() && at > self.read_at => Some(at),
            _ => None,
        }
    }
}

/// Why a [`Reading`] cannot be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadingError {
    /// The reported value cannot be read: a negative, infinite or NaN percentage, or a limit of 0.
    Value,
    /// A fixed window has a reset time with an unknown basis, or a known basis with no reset time.
    ResetBasis,
}

impl fmt::Display for ReadingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Value => f.write_str("a reading holds a value that cannot be read"),
            Self::ResetBasis => f.write_str("a reading's reset time and its basis do not agree"),
        }
    }
}

impl std::error::Error for ReadingError {}

/// The stored form of a [`Reading`], owning its meter when read and borrowing it when written.
#[derive(Serialize, Deserialize)]
struct RawReading<Meter = MeterId> {
    meter: Meter,
    reported: Reported,
    /// Written for readers of the stored form; never read back.
    #[serde(default, skip_deserializing)]
    left: Option<Left>,
    refill: RawRefill,
    #[serde(default)]
    status: Option<MeterStatus>,
    read_at: ServerTime,
    source: ReadingSource,
}

/// The stored form of a [`Refill`], tagged with the meter's shape.
#[derive(Serialize, Deserialize)]
#[serde(tag = "shape", rename_all = "snake_case")]
enum RawRefill {
    Fixed {
        #[serde(default)]
        resets_at: Option<ServerTime>,
        basis: ResetBasis,
    },
    Bucket {
        #[serde(default)]
        full_in_ms: Option<u64>,
    },
}

impl TryFrom<RawReading> for Reading {
    type Error = ReadingError;

    fn try_from(raw: RawReading) -> Result<Self, Self::Error> {
        let refill = match raw.refill {
            RawRefill::Fixed { resets_at, basis } => Refill::Reset { at: resets_at, basis },
            RawRefill::Bucket { full_in_ms } => Refill::Continuous { full_in: full_in_ms.map(Duration::from_millis) },
        };
        let reading = Self::new(raw.meter, raw.reported, refill, raw.read_at, raw.source)?;
        Ok(Self { status: raw.status, ..reading })
    }
}

impl Serialize for Reading {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let refill = match self.refill {
            Refill::Reset { at, basis } => RawRefill::Fixed { resets_at: at, basis },
            Refill::Continuous { full_in } => RawRefill::Bucket { full_in_ms: full_in.map(|d| u64::try_from(ceil_millis(d)).unwrap_or(u64::MAX)) },
        };
        RawReading {
            meter: &self.meter,
            reported: self.reported,
            left: Some(self.left),
            refill,
            status: self.status,
            read_at: self.read_at,
            source: self.source,
        }
        .serialize(serializer)
    }
}
