//! Cooperative cancellation shared between the code that asks for a stop and the work it stops.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use crate::process::Event;

/// A flag that any clone can set and every clone sees. A [`Command`](crate::Command) given one
/// with [`Command::cancel`](crate::Command::cancel) stops its program, and everything the program
/// started, once the flag is set. Setting it again has no further effect.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<State>);

#[derive(Debug, Default)]
struct State {
    canceled: AtomicBool,
    waiters: Mutex<Vec<Weak<Sender<Event>>>>,
}

impl CancelToken {
    /// A token that is not canceled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the flag and wakes every run using this token.
    pub fn cancel(&self) {
        if self.0.canceled.swap(true, Ordering::AcqRel) {
            return;
        }
        let waiters = std::mem::take(&mut *self.lock_waiters());
        for waiter in waiters.into_iter().filter_map(|waiter| waiter.upgrade()) {
            let _ = waiter.send(Event::TokenCanceled);
        }
    }

    /// Whether any clone has set the flag.
    pub fn is_canceled(&self) -> bool {
        self.0.canceled.load(Ordering::Acquire)
    }

    /// Registers a supervisor before its first cancellation check.
    pub(crate) fn subscribe(self, sender: Sender<Event>) -> Subscription {
        let sender = Arc::new(sender);
        {
            let mut waiters = self.lock_waiters();
            if !self.is_canceled() {
                waiters.push(Arc::downgrade(&sender));
            }
        }
        Subscription { token: self, sender }
    }

    fn lock_waiters(&self) -> MutexGuard<'_, Vec<Weak<Sender<Event>>>> {
        self.0.waiters.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) struct Subscription {
    token: CancelToken,
    sender: Arc<Sender<Event>>,
}

impl Subscription {
    pub(crate) fn is_canceled(&self) -> bool {
        self.token.is_canceled()
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let ended = Arc::downgrade(&self.sender);
        self.token.lock_waiters().retain(|waiter| !waiter.ptr_eq(&ended));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn cancellation_wakes_live_subscribers_once_and_releases_finished_ones() {
        let token = CancelToken::new();
        let (first, first_events) = mpsc::channel();
        let (second, second_events) = mpsc::channel();
        let (finished, finished_events) = mpsc::channel();
        let first_subscription = token.clone().subscribe(first);
        let second_subscription = token.clone().subscribe(second);
        drop(token.clone().subscribe(finished));
        assert_eq!(token.lock_waiters().len(), 2);

        token.cancel();
        token.cancel();
        assert!(first_subscription.is_canceled() && second_subscription.is_canceled());
        assert!(matches!(first_events.try_recv(), Ok(Event::TokenCanceled)));
        assert!(matches!(second_events.try_recv(), Ok(Event::TokenCanceled)));
        assert!(matches!(first_events.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert!(matches!(second_events.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert!(matches!(finished_events.try_recv(), Err(mpsc::TryRecvError::Disconnected)));

        let (late, late_events) = mpsc::channel();
        let late_subscription = token.subscribe(late);
        assert!(late_subscription.is_canceled());
        assert!(matches!(late_events.try_recv(), Err(mpsc::TryRecvError::Empty)));
    }
}
