//! A provider-neutral model for chat calls to hosted language models.
//!
//! This crate holds the types that every provider adapter, the accounts layer and the UI share,
//! with no I/O and no async runtime. It builds for `wasm32-unknown-unknown`.
//!
//! | Module | Types |
//! |--------|-------|
//! | [`time`] | [`ServerTime`]: a time on the provider's clock |
//! | [`usage`] | [`TokenUsage`]: the tokens one call used |
//! | [`meter`] | [`MeterId`] and [`Shape`]: one limit a provider counts against |
//! | [`left`] | [`Left`] and [`Shown`]: what is left of a meter, in basis points |
//! | [`reading`] | [`Reading`], [`Reported`], [`Refill`]: one report of a meter's state |
//! | [`error`] | [`CallError`] and [`Limit`]: why a call failed |
//!
//! Every figure is kept as what is left, rounded down, so a meter is never shown with more left
//! than the provider reported. Times are the provider's server times, so a device with a wrong
//! clock still reads a reset correctly once the caller applies its clock offset.
//!
//! Requests, the event stream, the `Provider` trait and the HTTP transport are not part of this
//! crate yet.

pub mod error;
pub mod left;
pub mod meter;
pub mod reading;
pub mod time;
pub mod usage;

pub use error::{CallError, Fault, Limit, LimitKind};
pub use left::{Left, Shown};
pub use meter::{MeterId, MeterIdError, Shape};
pub use reading::{MeterStatus, Reading, ReadingError, ReadingSource, Refill, Reported, ResetBasis};
pub use time::ServerTime;
pub use usage::TokenUsage;
