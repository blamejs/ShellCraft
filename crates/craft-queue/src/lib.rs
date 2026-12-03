//! Bounded queues that hand items from one thread to another without locks, and without
//! allocating after they are built.
//!
//! - [`Ring`] builds a ring of fixed capacity with one producer ([`Producer`]) or several
//!   ([`MultiProducer`]) and one [`Consumer`]. A send to a full ring follows the ring's [`Policy`]:
//!   the ring refuses it and hands the item back in [`TrySendError::Full`], or it drops the new
//!   item or its oldest item and counts the drop.
//! - [`Coalesce`] builds a queue over a fixed set of keys that keeps only the latest value of each
//!   key.
//! - [`Pool`] builds a [`SlotPool`] of reusable slots. A filled slot is shared as [`SlotRef`]
//!   handles, which can sit on several rings at once, and the slot returns to the pool when its last
//!   handle is dropped.
//! - [`Wake`] lets a waiting side continue. After a consumer found its queue empty, the next send
//!   calls the consumer's wake. After a producer found its ring full, or found no free slot in its
//!   pool, the next receive or release calls the producer's wake. The crate holds no OS wake
//!   primitive: the `mio` feature implements [`Wake`] for `mio::Waker`, and the `async` feature
//!   adds [`TaskWake`] for an async task.
//!
//! Every queue stores its items in a `crossbeam-queue` `ArrayQueue`, allocated once when the queue
//! is built. No call takes a lock or waits for an event. A send or a receive that meets no other
//! thread is one queue operation: an atomic compare-and-swap on the queue's head or tail and an
//! atomic store to the item's cell. Under contention the compare-and-swap is retried with a backoff
//! that spins and, after several failed tries, yields the thread (`std::thread::yield_now`). A send
//! that queues an item adds a fence and an atomic load of the consumer's state, and a receive adds
//! a fence when the producers have a wake.
//!
//! ```
//! use craft_queue::{Policy, Ring, TryRecvError, TrySendError};
//!
//! let (tx, rx) = Ring::new(2)?.policy(Policy::Reject).single_producer::<u32>();
//! tx.try_send(1)?;
//! tx.try_send(2)?;
//! assert_eq!(tx.try_send(3), Err(TrySendError::Full(3)));
//! assert_eq!(rx.try_recv(), Ok(1));
//! assert_eq!(rx.try_recv(), Ok(2));
//! assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod coalesce;
mod pool;
mod ring;
mod signal;
mod wake;

use std::fmt;

pub use coalesce::{Coalesce, CoalesceConsumer, CoalesceError, CoalesceIter, CoalesceProducer};
pub use pool::{Pool, SlotPool, SlotRef};
pub use ring::{Consumer, MultiProducer, Policy, Producer, Ring, TryIter, TryRecvError, TrySendError};
#[cfg(feature = "async")]
pub use wake::TaskWake;
pub use wake::Wake;

/// The largest capacity of a ring, the most keys of a coalescing queue and the most slots of a
/// pool: 1,048,576.
pub const MAX_CAPACITY: usize = 1 << 20;

/// A capacity, a key count or a slot count of 0 or above [`MAX_CAPACITY`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapacityError {
    requested: usize,
}

impl CapacityError {
    /// The capacity that was asked for.
    pub fn requested(&self) -> usize {
        self.requested
    }
}

impl fmt::Display for CapacityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a queue holds 1 to {MAX_CAPACITY} items, not {}", self.requested)
    }
}

impl std::error::Error for CapacityError {}

/// `capacity` when it is 1 to [`MAX_CAPACITY`].
fn check_capacity(capacity: usize) -> Result<usize, CapacityError> {
    if (1..=MAX_CAPACITY).contains(&capacity) { Ok(capacity) } else { Err(CapacityError { requested: capacity }) }
}

/// What a queue refused, dropped or replaced since it was built.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Counts {
    /// Sends that a full ring refused under [`Policy::Reject`].
    pub refused: u64,
    /// Items that a full ring dropped under [`Policy::DropNewest`] or [`Policy::DropOldest`].
    pub dropped: u64,
    /// Values that a coalescing queue replaced with a newer value for the same key.
    pub replaced: u64,
}

#[cfg(test)]
mod testing {
    //! Wakes for the tests.

    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread::Thread;

    use crate::Wake;

    /// Counts its calls.
    #[derive(Debug, Default)]
    pub struct CountWake(AtomicUsize);

    impl CountWake {
        pub fn calls(&self) -> usize {
            self.0.load(Ordering::SeqCst)
        }
    }

    impl Wake for CountWake {
        fn wake(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Unparks the thread that called [`ThreadWake::bind`].
    #[derive(Debug, Default)]
    pub struct ThreadWake(OnceLock<Thread>);

    impl ThreadWake {
        pub fn bind(&self) {
            self.0.get_or_init(std::thread::current);
        }
    }

    impl Wake for ThreadWake {
        fn wake(&self) {
            if let Some(thread) = self.0.get() {
                thread.unpark();
            }
        }
    }
}
