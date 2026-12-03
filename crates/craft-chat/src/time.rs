//! [`ServerTime`]: a point in time on the provider's clock.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// A point in time on the provider's clock, in whole milliseconds since the Unix epoch (UTC).
///
/// Readings and limits carry the provider's time as reported, never the local clock. Converting
/// it to a local time, and to a calendar date, is the caller's job.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ServerTime(i64);

impl ServerTime {
    /// The time `millis` milliseconds after the Unix epoch.
    pub const fn from_unix_millis(millis: i64) -> Self {
        Self(millis)
    }

    /// Milliseconds since the Unix epoch.
    pub const fn unix_millis(self) -> i64 {
        self.0
    }

    /// The time `after` later, rounded up to the next whole millisecond, or `None` when it does
    /// not fit.
    pub fn checked_add(self, after: Duration) -> Option<Self> {
        let millis = i64::try_from(ceil_millis(after)).ok()?;
        self.0.checked_add(millis).map(Self)
    }

    /// How long from `self` until `later`, or `None` when `later` is not after `self`.
    pub fn until(self, later: Self) -> Option<Duration> {
        let gap = later.0.checked_sub(self.0)?;
        u64::try_from(gap).ok().filter(|&ms| ms > 0).map(Duration::from_millis)
    }
}

/// `d` in milliseconds, rounded up, so a wait is never cut short.
pub(crate) fn ceil_millis(d: Duration) -> u128 {
    d.as_millis() + u128::from(!d.subsec_nanos().is_multiple_of(1_000_000))
}
