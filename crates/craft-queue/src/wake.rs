//! [`Wake`], and its implementations behind the `mio` and `async` features.

/// Lets a side that waits on a queue continue.
///
/// A queue calls `wake` on the thread that sent, received or released, after the waiting side
/// announced its wait, and at most once per announcement. The call must return without blocking.
/// The waiting side may not have started to wait yet when the call comes, so the wake must stay
/// pending until it does: a `mio::Waker` leaves its `Poll` ready, a thread's `unpark` makes its next
/// `park` return, and an async waker schedules the task again.
pub trait Wake: Send + Sync {
    /// Lets the waiting side continue.
    fn wake(&self);
}

#[cfg(all(feature = "mio", not(target_arch = "wasm32")))]
impl Wake for mio::Waker {
    /// Calls `mio::Waker::wake`. That call fails only when its `Poll` is gone, and its error is
    /// ignored.
    fn wake(&self) {
        let _ = mio::Waker::wake(self);
    }
}

#[cfg(feature = "async")]
pub use task::TaskWake;

#[cfg(feature = "async")]
mod task {
    use std::task::Waker;

    use crossbeam_queue::ArrayQueue;

    use super::Wake;

    /// A [`Wake`] for one async task: it wakes the task waker registered last.
    ///
    /// The task registers its waker and then tries the queue. A send that follows a receive that
    /// found the queue empty wakes the task.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use std::task::{Context, Poll, Waker};
    ///
    /// use craft_queue::{Consumer, Ring, TaskWake, TryRecvError};
    ///
    /// fn poll_recv(rx: &Consumer<u32>, wake: &TaskWake, cx: &mut Context<'_>) -> Poll<Option<u32>> {
    ///     wake.register(cx.waker());
    ///     match rx.try_recv() {
    ///         Ok(item) => Poll::Ready(Some(item)),
    ///         Err(TryRecvError::Empty) => Poll::Pending,
    ///         Err(TryRecvError::Closed) => Poll::Ready(None),
    ///     }
    /// }
    ///
    /// let wake = Arc::new(TaskWake::new());
    /// let (tx, rx) = Ring::new(8)?.wake_consumer(wake.clone()).single_producer::<u32>();
    /// let mut cx = Context::from_waker(Waker::noop());
    /// assert_eq!(poll_recv(&rx, &wake, &mut cx), Poll::Pending);
    /// tx.try_send(7)?;
    /// assert_eq!(poll_recv(&rx, &wake, &mut cx), Poll::Ready(Some(7)));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[derive(Debug)]
    pub struct TaskWake {
        waker: ArrayQueue<Waker>,
    }

    impl TaskWake {
        /// A `TaskWake` with no waker registered.
        pub fn new() -> TaskWake {
            TaskWake { waker: ArrayQueue::new(1) }
        }

        /// Registers the waker of the task that will wait, in place of the one registered before.
        pub fn register(&self, waker: &Waker) {
            drop(self.waker.force_push(waker.clone()));
        }
    }

    impl Default for TaskWake {
        fn default() -> TaskWake {
            TaskWake::new()
        }
    }

    impl Wake for TaskWake {
        /// Wakes the registered waker and removes it.
        fn wake(&self) {
            if let Some(waker) = self.waker.pop() {
                waker.wake();
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::task::Waker;

        use super::TaskWake;
        use crate::{Ring, TryRecvError};

        /// A task waker that counts its wakes.
        #[derive(Default)]
        struct Count(AtomicUsize);

        impl std::task::Wake for Count {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        #[test]
        fn a_send_wakes_the_task_waker_registered_last() {
            let wake = Arc::new(TaskWake::new());
            let (tx, rx) = Ring::new(4).unwrap().wake_consumer(wake.clone()).single_producer::<u32>();
            let first = Arc::new(Count::default());
            let second = Arc::new(Count::default());
            wake.register(&Waker::from(first.clone()));
            wake.register(&Waker::from(second.clone()));
            assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
            tx.try_send(1).unwrap();
            assert_eq!(first.0.load(Ordering::SeqCst), 0);
            assert_eq!(second.0.load(Ordering::SeqCst), 1);
        }
    }
}

#[cfg(test)]
#[cfg(all(feature = "mio", not(target_arch = "wasm32")))]
mod mio_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use mio::{Events, Poll, Token, Waker};

    use crate::{Ring, TryRecvError};

    const WAKE: Token = Token(1);

    /// How many wake events `poll` has ready now. It polls without waiting.
    fn ready(poll: &mut Poll) -> usize {
        let mut events = Events::with_capacity(4);
        poll.poll(&mut events, Some(Duration::ZERO)).unwrap();
        events.iter().filter(|event| event.token() == WAKE).count()
    }

    #[test]
    fn a_send_to_a_consumer_that_found_the_ring_empty_makes_its_poll_ready() {
        let mut poll = Poll::new().unwrap();
        let waker = Arc::new(Waker::new(poll.registry(), WAKE).unwrap());
        let (tx, rx) = Ring::new(4).unwrap().wake_consumer(waker).single_producer::<u32>();
        tx.try_send(1).unwrap();
        assert_eq!(ready(&mut poll), 0, "the consumer had not found the ring empty");
        assert_eq!(rx.try_recv(), Ok(1));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        tx.try_send(2).unwrap();
        assert_eq!(ready(&mut poll), 1);
    }
}
