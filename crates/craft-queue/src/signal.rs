//! The handshake between a side that is about to wait on a queue and the side that lets it
//! continue.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering, fence};

use crate::Wake;

/// One side's wake, and whether that side announced that it waits.
///
/// The side that found the queue empty (or full, or without a free slot) calls [`Signal::arm`] and
/// then looks at the queue once more. The other side calls [`Signal::notify`] after each change to
/// the queue. Each of the two issues a sequentially consistent fence between its flag access and
/// its queue access, so either the second look sees the change or `notify` sees the flag and calls
/// the wake.
pub(crate) struct Signal {
    wake: Option<Arc<dyn Wake>>,
    armed: AtomicBool,
}

impl Signal {
    pub(crate) fn new(wake: Option<Arc<dyn Wake>>) -> Signal {
        Signal { wake, armed: AtomicBool::new(false) }
    }

    pub(crate) fn has_wake(&self) -> bool {
        self.wake.is_some()
    }

    /// Announces that this side waits. The caller looks at the queue again after it returns.
    pub(crate) fn arm(&self) {
        if self.wake.is_some() {
            self.armed.store(true, Ordering::Release);
            fence(Ordering::SeqCst);
        }
    }

    /// Withdraws the announcement of a side that found what it waited for on its second look. Only
    /// a side with one member calls it: one of several producers that cleared the flag could hide
    /// the wait of another.
    pub(crate) fn disarm(&self) {
        self.armed.store(false, Ordering::Relaxed);
    }

    /// Calls the wake when the waiting side announced a wait, and clears the announcement.
    pub(crate) fn notify(&self) {
        if self.wake.is_some() {
            fence(Ordering::SeqCst);
            self.notify_fenced();
        }
    }

    /// [`Signal::notify`] for a caller that issued a sequentially consistent fence after its change
    /// to the queue.
    pub(crate) fn notify_fenced(&self) {
        if let Some(wake) = &self.wake
            && self.armed.load(Ordering::Relaxed)
            && self.armed.swap(false, Ordering::Acquire)
        {
            wake.wake();
        }
    }
}

impl fmt::Debug for Signal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Signal").field("wake", &self.wake.is_some()).field("armed", &self.armed.load(Ordering::Relaxed)).finish()
    }
}
