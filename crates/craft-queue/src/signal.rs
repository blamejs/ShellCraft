//! The handshake between a side that is about to wait on a queue and the side that lets it
//! continue.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering, fence};

use crate::Wake;

const CLOSING: usize = 1 << (usize::BITS - 1);
const DRAIN_ALLOWED: usize = CLOSING >> 1;
const DRAIN_CLAIMED: usize = CLOSING >> 2;
const READY_TO_DRAIN: usize = CLOSING | DRAIN_ALLOWED;

/// Couples close admission with the in-flight sender count. The consumer either drains
/// immediately after announcing closure, or the last sender drains after releasing its slots.
#[derive(Default)]
pub(crate) struct QueueClose(AtomicUsize);

impl QueueClose {
    pub(crate) fn enter<F: FnOnce()>(&self, drain: F) -> ActiveSend<'_, F> {
        let previous = self.0.fetch_add(1, Ordering::AcqRel);
        ActiveSend { close: self, allowed: previous & CLOSING == 0, drain: Some(drain) }
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.0.load(Ordering::Acquire) & CLOSING != 0
    }

    pub(crate) fn close(&self, wake: impl FnOnce(), drain: impl FnOnce()) {
        self.0.fetch_or(CLOSING, Ordering::AcqRel);
        wake();
        self.0.fetch_or(DRAIN_ALLOWED, Ordering::AcqRel);
        if self.claim_drain() {
            drain();
        }
    }

    fn claim_drain(&self) -> bool {
        self.0.compare_exchange(READY_TO_DRAIN, READY_TO_DRAIN | DRAIN_CLAIMED, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

pub(crate) struct ActiveSend<'a, F: FnOnce()> {
    close: &'a QueueClose,
    pub(crate) allowed: bool,
    drain: Option<F>,
}

impl<F: FnOnce()> Drop for ActiveSend<'_, F> {
    fn drop(&mut self) {
        let previous = self.close.0.fetch_sub(1, Ordering::AcqRel);
        if previous == READY_TO_DRAIN + 1
            && self.close.claim_drain()
            && let Some(drain) = self.drain.take()
        {
            drain();
        }
    }
}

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
