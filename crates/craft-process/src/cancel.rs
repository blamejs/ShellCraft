//! Cooperative cancellation shared between the code that asks for a stop and the work it stops.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A flag that any clone can set and every clone sees. A [`Command`](crate::Command) given one
/// with [`Command::cancel`](crate::Command::cancel) stops its program, and everything the program
/// started, once the flag is set. Setting it again has no further effect.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// A token that is not canceled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the flag.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Whether any clone has set the flag.
    pub fn is_canceled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}
