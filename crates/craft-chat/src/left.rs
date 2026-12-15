//! [`Left`]: what is left of a meter, in basis points, and [`Shown`], the figure a person sees.
//!
//! Every conversion rounds toward less left, so a meter is never shown with more left than the
//! provider reported: 37.4% used is 62.6% left, which is shown as 62%. There are two exceptions.
//! A meter with less than one basis point left counts as one basis point, so that only a meter
//! with nothing left is empty. A percentage used within a millionth of a basis point of a whole
//! basis point counts as that basis point.

use serde::{Deserialize, Serialize};

/// Basis points in a whole meter.
pub const FULL_BASIS_POINTS: u16 = 10_000;

/// What is left of a meter, in basis points from 0 (spent) to 10,000 (full).
///
/// The value is an integer so that drawing it does no floating-point work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct Left(u16);

impl Left {
    /// A full meter.
    pub const FULL: Self = Self(FULL_BASIS_POINTS);
    /// A spent meter.
    pub const EMPTY: Self = Self(0);

    /// `basis_points` left, or `None` above [`FULL_BASIS_POINTS`].
    pub const fn from_basis_points(basis_points: u16) -> Option<Self> {
        if basis_points <= FULL_BASIS_POINTS { Some(Self(basis_points)) } else { None }
    }

    /// What is left when `used` percent is used, rounded down to a whole basis point. Less than
    /// 100% used leaves at least one basis point.
    ///
    /// 100% or more used leaves nothing. Returns `None` for a negative, infinite or NaN value.
    pub fn from_used_percent(used: f64) -> Option<Self> {
        if !used.is_finite() || used < 0.0 {
            return None;
        }
        if used >= 100.0 {
            return Some(Self::EMPTY);
        }
        let used_bp = used * 100.0;
        // A decimal percentage such as 37.4 has no exact binary form; within a millionth of a
        // basis point the value counts as that whole basis point instead of the next one up.
        let nearest = used_bp.round();
        let used_bp = if (used_bp - nearest).abs() < 1e-6 { nearest } else { used_bp.ceil() };
        // `used_bp` is a whole number from 0 to 10,000 here, so the conversion is exact.
        let used_bp = used_bp as u16;
        Some(Self(FULL_BASIS_POINTS.saturating_sub(used_bp).max(1)))
    }

    /// What is left when `remaining` of `limit` units remain, rounded down to a whole basis point.
    /// Any units remaining leave at least one basis point.
    ///
    /// More remaining than the limit counts as full. Returns `None` when `limit` is 0.
    pub fn from_remaining(remaining: u64, limit: u64) -> Option<Self> {
        if limit == 0 {
            return None;
        }
        if remaining == 0 {
            return Some(Self::EMPTY);
        }
        let bp = u128::from(remaining.min(limit)) * u128::from(FULL_BASIS_POINTS) / u128::from(limit);
        // `bp` is at most 10,000 because `remaining` is at most `limit`.
        u16::try_from(bp.max(1)).ok().map(Self)
    }

    /// Basis points left, from 0 to 10,000.
    pub const fn basis_points(self) -> u16 {
        self.0
    }

    /// True when nothing is left.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The figure to show: whole percent left, rounded down.
    pub const fn shown(self) -> Shown {
        match self.0 {
            0 => Shown::Empty,
            1..=99 => Shown::UnderOnePercent,
            // At most 100, because the value is at most 10,000.
            bp => Shown::Percent((bp / 100) as u8),
        }
    }
}

impl TryFrom<u16> for Left {
    type Error = String;

    fn try_from(basis_points: u16) -> Result<Self, Self::Error> {
        Self::from_basis_points(basis_points).ok_or_else(|| format!("{basis_points} basis points left is more than {FULL_BASIS_POINTS}"))
    }
}

impl From<Left> for u16 {
    fn from(left: Left) -> Self {
        left.0
    }
}

/// The figure a person sees for a [`Left`] value. The caller turns it into translated text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shown {
    /// This many whole percent left, from 1 to 100.
    Percent(u8),
    /// Something left, but less than 1%.
    UnderOnePercent,
    /// Nothing left.
    Empty,
}
