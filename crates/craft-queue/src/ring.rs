//! Rings of fixed capacity with one producer or several, and one consumer.

use std::cell::Cell;
use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, fence};

use crossbeam_queue::ArrayQueue;

use crate::signal::Signal;
use crate::{CapacityError, Counts, Wake, check_capacity};

/// What a send to a full ring does. A ring has one policy, set when it is built.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Policy {
    /// The ring refuses the send: `try_send` returns [`TrySendError::Full`] with the item, and the
    /// ring counts the refusal in [`Counts::refused`]. The producer keeps the item and stops reading
    /// its source until the ring calls its wake (backpressure), or reports the error (reject).
    #[default]
    Reject,
    /// The ring drops the new item and counts it in [`Counts::dropped`], and `try_send` returns
    /// `Ok`.
    DropNewest,
    /// The ring drops its oldest item, queues the new one and counts the drop in
    /// [`Counts::dropped`], and `try_send` returns `Ok`.
    DropOldest,
}

/// The settings a ring is built from: its capacity, its [`Policy`] and the wakes of its two sides.
///
/// ```
/// use craft_queue::{Policy, Ring};
///
/// let (tx, rx) = Ring::new(2)?.policy(Policy::DropOldest).single_producer::<u32>();
/// for n in 1..=3 {
///     tx.try_send(n)?;
/// }
/// assert_eq!(rx.try_iter().collect::<Vec<_>>(), [2, 3]);
/// assert_eq!(tx.counts().dropped, 1);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone)]
pub struct Ring {
    capacity: usize,
    policy: Policy,
    consumer_wake: Option<Arc<dyn Wake>>,
    producer_wake: Option<Arc<dyn Wake>>,
}

impl Ring {
    /// A ring that holds at most `capacity` items, with [`Policy::Reject`] and no wakes.
    ///
    /// # Errors
    ///
    /// [`CapacityError`] when `capacity` is 0 or above [`MAX_CAPACITY`](crate::MAX_CAPACITY).
    pub fn new(capacity: usize) -> Result<Ring, CapacityError> {
        Ok(Ring { capacity: check_capacity(capacity)?, policy: Policy::default(), consumer_wake: None, producer_wake: None })
    }

    /// Sets what a send to the full ring does.
    pub fn policy(mut self, policy: Policy) -> Ring {
        self.policy = policy;
        self
    }

    /// Sets the consumer's wake. After [`Consumer::try_recv`] found the ring empty, the next send
    /// calls it, and so does the drop of the last producer.
    pub fn wake_consumer(mut self, wake: Arc<dyn Wake>) -> Ring {
        self.consumer_wake = Some(wake);
        self
    }

    /// Sets the producers' wake. After a send found the ring full under [`Policy::Reject`], the
    /// next receive calls it, and so does the drop of the consumer. The ring calls it once for all
    /// of its producers, so with several producers it must reach every producer that waits. A ring
    /// under another policy never calls it.
    pub fn wake_producer(mut self, wake: Arc<dyn Wake>) -> Ring {
        self.producer_wake = Some(wake);
        self
    }

    /// Builds the ring with one producer.
    pub fn single_producer<T>(self) -> (Producer<T>, Consumer<T>) {
        let shared = self.build();
        (Producer { shared: Arc::clone(&shared) }, Consumer { shared, _one_thread: PhantomData })
    }

    /// Builds the ring with a producer that can be cloned for more producers.
    pub fn multi_producer<T>(self) -> (MultiProducer<T>, Consumer<T>) {
        let shared = self.build();
        (MultiProducer { shared: Arc::clone(&shared) }, Consumer { shared, _one_thread: PhantomData })
    }

    fn build<T>(self) -> Arc<Shared<T>> {
        Arc::new(Shared {
            queue: ArrayQueue::new(self.capacity),
            policy: self.policy,
            readable: Signal::new(self.consumer_wake),
            // Only a send under `Reject` waits for room, so the other policies keep no producers' wake
            // and their receives skip its fence.
            writable: Signal::new(self.producer_wake.filter(|_| self.policy == Policy::Reject)),
            producers: AtomicUsize::new(1),
            consumer_alive: AtomicBool::new(true),
            refused: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        })
    }
}

impl fmt::Debug for Ring {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ring")
            .field("capacity", &self.capacity)
            .field("policy", &self.policy)
            .field("consumer_wake", &self.consumer_wake.is_some())
            .field("producer_wake", &self.producer_wake.is_some())
            .finish()
    }
}

/// The state that the producers and the consumer of a ring share.
struct Shared<T> {
    queue: ArrayQueue<T>,
    policy: Policy,
    /// The consumer's side: it waits for an item.
    readable: Signal,
    /// The producers' side: they wait for room.
    writable: Signal,
    producers: AtomicUsize,
    consumer_alive: AtomicBool,
    refused: AtomicU64,
    dropped: AtomicU64,
}

impl<T> Shared<T> {
    fn send(&self, item: T) -> Result<(), TrySendError<T>> {
        if !self.consumer_alive.load(Ordering::Acquire) {
            return Err(TrySendError::Closed(item));
        }
        self.send_open(item)
    }

    /// The send after the closed check. When the consumer dropped after that check, the item can
    /// land in the ring after the consumer's drop emptied it: the send then empties the ring itself.
    /// The consumer's drop and this send each issue a sequentially consistent fence between their
    /// two steps, so either the drop's drain finds the item or the send sees the drop.
    fn send_open(&self, item: T) -> Result<(), TrySendError<T>> {
        match self.policy {
            Policy::Reject => self.push_or_refuse(item)?,
            Policy::DropNewest => {
                if self.queue.push(item).is_err() {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                    return Ok(());
                }
            }
            Policy::DropOldest => {
                if self.queue.force_push(item).is_some() {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        fence(Ordering::SeqCst);
        if !self.consumer_alive.load(Ordering::Relaxed) {
            while self.queue.pop().is_some() {}
            return Ok(());
        }
        self.readable.notify_fenced();
        Ok(())
    }

    /// Queues `item`, or refuses it when the ring is full. On a full ring with a producers' wake,
    /// it announces the wait and tries once more: a receive that made room in between either lets
    /// the second try in or calls the producers' wake. A consumer dropped in between either calls
    /// the wake or is seen here, and the send then fails with [`TrySendError::Closed`].
    fn push_or_refuse(&self, item: T) -> Result<(), TrySendError<T>> {
        let Err(mut item) = self.queue.push(item) else { return Ok(()) };
        if self.writable.has_wake() {
            self.writable.arm();
            match self.queue.push(item) {
                Ok(()) => return Ok(()),
                Err(back) => item = back,
            }
            if !self.consumer_alive.load(Ordering::Acquire) {
                return Err(TrySendError::Closed(item));
            }
        }
        self.refused.fetch_add(1, Ordering::Relaxed);
        Err(TrySendError::Full(item))
    }

    fn counts(&self) -> Counts {
        Counts { refused: self.refused.load(Ordering::Relaxed), dropped: self.dropped.load(Ordering::Relaxed), replaced: 0 }
    }

    fn drop_producer(&self) {
        if self.producers.fetch_sub(1, Ordering::Release) == 1 {
            self.readable.notify();
        }
    }
}

/// The methods that [`Producer`] and [`MultiProducer`] share.
macro_rules! sender_methods {
    () => {
        /// Sends `item`. When the ring is full, the ring's [`Policy`] decides what happens. A send
        /// that runs while the consumer is dropped can return `Ok`, and the item is then dropped.
        ///
        /// # Errors
        ///
        /// [`TrySendError::Full`] with the item when the ring is full under [`Policy::Reject`], and
        /// [`TrySendError::Closed`] with the item when the consumer is gone.
        pub fn try_send(&self, item: T) -> Result<(), TrySendError<T>> {
            self.shared.send(item)
        }

        /// What the ring refused and dropped so far.
        pub fn counts(&self) -> Counts {
            self.shared.counts()
        }

        /// The most items the ring holds.
        pub fn capacity(&self) -> usize {
            self.shared.queue.capacity()
        }

        /// How many items the ring holds now. Another thread can change it at any time.
        pub fn len(&self) -> usize {
            self.shared.queue.len()
        }

        /// Whether the ring is empty now. Another thread can change it at any time.
        pub fn is_empty(&self) -> bool {
            self.shared.queue.is_empty()
        }

        /// Whether the consumer is gone, so that every send fails with [`TrySendError::Closed`].
        pub fn is_closed(&self) -> bool {
            !self.shared.consumer_alive.load(Ordering::Acquire)
        }
    };
}

/// The sending side of a ring with one producer.
pub struct Producer<T> {
    shared: Arc<Shared<T>>,
}

impl<T> Producer<T> {
    sender_methods!();
}

impl<T> Drop for Producer<T> {
    fn drop(&mut self) {
        self.shared.drop_producer();
    }
}

impl<T> fmt::Debug for Producer<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Producer").field("capacity", &self.capacity()).field("len", &self.len()).finish()
    }
}

/// The sending side of a ring with several producers. Each clone is one more producer.
pub struct MultiProducer<T> {
    shared: Arc<Shared<T>>,
}

impl<T> MultiProducer<T> {
    sender_methods!();
}

impl<T> Clone for MultiProducer<T> {
    fn clone(&self) -> MultiProducer<T> {
        self.shared.producers.fetch_add(1, Ordering::Relaxed);
        MultiProducer { shared: Arc::clone(&self.shared) }
    }
}

impl<T> Drop for MultiProducer<T> {
    fn drop(&mut self) {
        self.shared.drop_producer();
    }
}

impl<T> fmt::Debug for MultiProducer<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MultiProducer").field("capacity", &self.capacity()).field("len", &self.len()).finish()
    }
}

/// The receiving side of a ring. It is used from one thread at a time: it can move to another
/// thread, but it cannot be shared or cloned.
pub struct Consumer<T> {
    shared: Arc<Shared<T>>,
    _one_thread: PhantomData<Cell<()>>,
}

impl<T> Consumer<T> {
    /// Takes the oldest item.
    ///
    /// When the ring is empty, the next send calls the consumer's wake, and so does the drop of
    /// the last producer.
    ///
    /// # Errors
    ///
    /// [`TryRecvError::Empty`] when the ring is empty, and [`TryRecvError::Closed`] when it is empty
    /// and every producer is gone.
    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        let s = &*self.shared;
        if let Some(item) = s.queue.pop() {
            s.writable.notify();
            return Ok(item);
        }
        if s.readable.has_wake() {
            s.readable.arm();
            if let Some(item) = s.queue.pop() {
                s.readable.disarm();
                s.writable.notify();
                return Ok(item);
            }
        }
        if s.producers.load(Ordering::Acquire) == 0 {
            // The producers' last sends happened before their drops, so one more look finds them.
            return match s.queue.pop() {
                Some(item) => {
                    s.writable.notify();
                    Ok(item)
                }
                None => Err(TryRecvError::Closed),
            };
        }
        Err(TryRecvError::Empty)
    }

    /// An iterator that takes items until the ring is empty.
    pub fn try_iter(&self) -> TryIter<'_, T> {
        TryIter { consumer: self }
    }

    /// What the ring refused and dropped so far.
    pub fn counts(&self) -> Counts {
        self.shared.counts()
    }

    /// The most items the ring holds.
    pub fn capacity(&self) -> usize {
        self.shared.queue.capacity()
    }

    /// How many items the ring holds now. A producer can add one at any time.
    pub fn len(&self) -> usize {
        self.shared.queue.len()
    }

    /// Whether the ring is empty now. A producer can add an item at any time.
    pub fn is_empty(&self) -> bool {
        self.shared.queue.is_empty()
    }

    /// Whether every producer is gone and the ring is empty.
    pub fn is_closed(&self) -> bool {
        self.shared.producers.load(Ordering::Acquire) == 0 && self.shared.queue.is_empty()
    }
}

impl<T> Drop for Consumer<T> {
    /// Closes the ring and wakes producers before dropping the items left in it.
    fn drop(&mut self) {
        let s = &*self.shared;
        s.consumer_alive.store(false, Ordering::Release);
        fence(Ordering::SeqCst);
        s.writable.notify_fenced();
        while s.queue.pop().is_some() {}
    }
}

impl<T> fmt::Debug for Consumer<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Consumer").field("capacity", &self.capacity()).field("len", &self.len()).finish()
    }
}

/// Takes items from a [`Consumer`] until its ring is empty. Made by [`Consumer::try_iter`].
#[derive(Debug)]
pub struct TryIter<'a, T> {
    consumer: &'a Consumer<T>,
}

impl<T> Iterator for TryIter<'_, T> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        self.consumer.try_recv().ok()
    }
}

/// Why [`Producer::try_send`] or [`MultiProducer::try_send`] did not queue an item. The item comes
/// back in the error.
#[derive(PartialEq, Eq)]
pub enum TrySendError<T> {
    /// The ring is full and its policy is [`Policy::Reject`].
    Full(T),
    /// The consumer is gone.
    Closed(T),
}

impl<T> TrySendError<T> {
    /// The item that was not queued.
    pub fn into_inner(self) -> T {
        match self {
            TrySendError::Full(item) | TrySendError::Closed(item) => item,
        }
    }
}

impl<T> fmt::Debug for TrySendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TrySendError::Full(_) => f.write_str("Full(..)"),
            TrySendError::Closed(_) => f.write_str("Closed(..)"),
        }
    }
}

impl<T> fmt::Display for TrySendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TrySendError::Full(_) => f.write_str("the queue is full"),
            TrySendError::Closed(_) => f.write_str("the queue's consumer is gone"),
        }
    }
}

impl<T> std::error::Error for TrySendError<T> {}

/// Why a receive returned no item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TryRecvError {
    /// The queue is empty.
    Empty,
    /// The queue is empty and every producer is gone.
    Closed,
}

impl fmt::Display for TryRecvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TryRecvError::Empty => f.write_str("the queue is empty"),
            TryRecvError::Closed => f.write_str("the queue is empty and its producers are gone"),
        }
    }
}

impl std::error::Error for TryRecvError {}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::mpsc;
    use std::thread;

    use super::*;
    use crate::MAX_CAPACITY;
    use crate::testing::{CountWake, ThreadWake};

    #[test]
    fn reject_refuses_a_send_to_a_full_ring_and_hands_the_item_back() {
        let (tx, rx) = Ring::new(2).unwrap().single_producer::<u32>();
        tx.try_send(1).unwrap();
        tx.try_send(2).unwrap();
        assert_eq!(tx.try_send(3), Err(TrySendError::Full(3)));
        assert_eq!(tx.counts().refused, 1);
        assert_eq!(rx.try_recv(), Ok(1));
        tx.try_send(3).unwrap();
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [2, 3]);
    }

    #[test]
    fn drop_newest_keeps_the_items_already_queued() {
        let (tx, rx) = Ring::new(2).unwrap().policy(Policy::DropNewest).single_producer::<u32>();
        for n in 1..=4 {
            tx.try_send(n).unwrap();
        }
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [1, 2]);
        assert_eq!(rx.counts().dropped, 2);
    }

    #[test]
    fn drop_oldest_keeps_the_newest_items_in_order() {
        let (tx, rx) = Ring::new(3).unwrap().policy(Policy::DropOldest).single_producer::<u32>();
        for n in 1..=5 {
            tx.try_send(n).unwrap();
        }
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [3, 4, 5]);
        assert_eq!(tx.counts().dropped, 2);
    }

    #[test]
    fn a_consumer_that_found_the_ring_empty_is_woken_by_the_next_send_only() {
        let wake = Arc::new(CountWake::default());
        let (tx, rx) = Ring::new(4).unwrap().wake_consumer(wake.clone()).single_producer::<u32>();
        tx.try_send(1).unwrap();
        assert_eq!(wake.calls(), 0, "the consumer had not found the ring empty");
        assert_eq!(rx.try_recv(), Ok(1));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        tx.try_send(2).unwrap();
        tx.try_send(3).unwrap();
        assert_eq!(wake.calls(), 1);
        assert_eq!(rx.try_iter().count(), 2);
        tx.try_send(4).unwrap();
        assert_eq!(wake.calls(), 2);
    }

    #[test]
    fn a_producer_that_found_the_ring_full_is_woken_by_the_next_receive_only() {
        let wake = Arc::new(CountWake::default());
        let (tx, rx) = Ring::new(1).unwrap().wake_producer(wake.clone()).single_producer::<u32>();
        tx.try_send(1).unwrap();
        assert_eq!(rx.try_recv(), Ok(1));
        assert_eq!(wake.calls(), 0, "the producer had not found the ring full");
        tx.try_send(2).unwrap();
        assert_eq!(tx.try_send(3), Err(TrySendError::Full(3)));
        assert_eq!(rx.try_recv(), Ok(2));
        assert_eq!(wake.calls(), 1);
        tx.try_send(3).unwrap();
        assert_eq!(rx.try_recv(), Ok(3));
        assert_eq!(wake.calls(), 1);
    }

    #[test]
    fn a_ring_that_drops_items_never_calls_the_producers_wake() {
        for policy in [Policy::DropNewest, Policy::DropOldest] {
            let wake = Arc::new(CountWake::default());
            let (tx, rx) = Ring::new(1).unwrap().policy(policy).wake_producer(wake.clone()).single_producer::<u32>();
            tx.try_send(1).unwrap();
            tx.try_send(2).unwrap();
            assert!(!tx.shared.writable.has_wake(), "{policy:?}");
            assert!(rx.try_recv().is_ok());
            drop(rx);
            assert_eq!(wake.calls(), 0, "{policy:?}");
        }
    }

    #[test]
    fn dropping_the_consumer_closes_the_ring_and_wakes_a_waiting_producer() {
        let wake = Arc::new(CountWake::default());
        let (tx, rx) = Ring::new(1).unwrap().wake_producer(wake.clone()).single_producer::<u32>();
        tx.try_send(1).unwrap();
        assert_eq!(tx.try_send(2), Err(TrySendError::Full(2)));
        drop(rx);
        assert_eq!(wake.calls(), 1);
        assert!(tx.is_closed());
        assert_eq!(tx.try_send(3), Err(TrySendError::Closed(3)));
    }

    #[test]
    fn dropping_the_consumer_wakes_a_producer_before_dropping_items() {
        #[derive(Debug)]
        struct Item(bool);

        impl Drop for Item {
            fn drop(&mut self) {
                assert!(!self.0, "a user payload panics on drop");
            }
        }

        let wake = Arc::new(CountWake::default());
        let (tx, rx) = Ring::new(1).unwrap().wake_producer(wake.clone()).single_producer();
        tx.try_send(Item(true)).unwrap();
        assert!(matches!(tx.try_send(Item(false)), Err(TrySendError::Full(_))));

        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(rx)));
        assert!(outcome.is_err());
        assert!(tx.is_closed());
        assert_eq!(wake.calls(), 1, "the producer sees closure even when an item panics on drop");
    }

    #[test]
    fn a_send_that_finds_the_ring_full_after_the_consumer_dropped_is_closed() {
        let wake = Arc::new(CountWake::default());
        let (tx, rx) = Ring::new(1).unwrap().wake_producer(wake.clone()).multi_producer::<u32>();
        drop(rx);
        // Another producer's send passed the closed check before the drop and filled the ring after it.
        tx.shared.queue.push(1).unwrap();
        assert_eq!(tx.shared.push_or_refuse(2), Err(TrySendError::Closed(2)));
        assert_eq!(tx.counts().refused, 0);
        assert_eq!(wake.calls(), 0, "the consumer's drop found no producer waiting");
    }

    #[test]
    fn an_item_queued_after_the_consumer_dropped_is_dropped_by_its_send() {
        struct Counted(Arc<AtomicUsize>);
        impl Drop for Counted {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let drops = Arc::new(AtomicUsize::new(0));
        for policy in [Policy::Reject, Policy::DropNewest, Policy::DropOldest] {
            drops.store(0, Ordering::SeqCst);
            let (tx, rx) = Ring::new(2).unwrap().policy(policy).single_producer::<Counted>();
            drop(rx);
            // The send passed the closed check before the drop and queues its item after it.
            assert!(tx.shared.send_open(Counted(drops.clone())).is_ok(), "{policy:?}");
            assert!(tx.is_empty(), "{policy:?}");
            assert_eq!(drops.load(Ordering::SeqCst), 1, "{policy:?}");
        }
    }

    #[test]
    fn the_consumer_takes_what_is_left_after_the_last_producer_drops() {
        let (tx, rx) = Ring::new(4).unwrap().multi_producer::<u32>();
        let other = tx.clone();
        tx.try_send(1).unwrap();
        drop(tx);
        other.try_send(2).unwrap();
        drop(other);
        assert!(!rx.is_closed());
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [1, 2]);
        assert_eq!(rx.try_recv(), Err(TryRecvError::Closed));
        assert!(rx.is_closed());
    }

    #[test]
    fn the_drop_of_the_last_producer_wakes_a_waiting_consumer() {
        let wake = Arc::new(CountWake::default());
        let (tx, rx) = Ring::new(4).unwrap().wake_consumer(wake.clone()).multi_producer::<u32>();
        let other = tx.clone();
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        drop(tx);
        assert_eq!(wake.calls(), 0, "one producer is left");
        drop(other);
        assert_eq!(wake.calls(), 1);
        assert_eq!(rx.try_recv(), Err(TryRecvError::Closed));
    }

    #[test]
    fn a_waiting_consumer_receives_an_item_that_arrives_late() {
        let wake = Arc::new(ThreadWake::default());
        let (tx, rx) = Ring::new(2).unwrap().wake_consumer(wake.clone()).single_producer::<u32>();
        let (waiting_tx, waiting_rx) = mpsc::channel();
        let consumer = thread::spawn(move || {
            wake.bind();
            let mut told = false;
            loop {
                match rx.try_recv() {
                    Ok(item) => return Some(item),
                    Err(TryRecvError::Empty) => {
                        if !told {
                            told = waiting_tx.send(()).is_ok();
                        }
                        thread::park();
                    }
                    Err(TryRecvError::Closed) => return None,
                }
            }
        });
        waiting_rx.recv().unwrap();
        tx.try_send(5).unwrap();
        assert_eq!(consumer.join().unwrap(), Some(5));
    }

    #[test]
    fn items_from_many_producers_arrive_once_each_and_in_order() {
        const PRODUCERS: u32 = 4;
        const ITEMS: u32 = 20_000;
        let wake = Arc::new(ThreadWake::default());
        wake.bind();
        let (tx, rx) = Ring::new(8).unwrap().wake_consumer(wake.clone()).multi_producer::<(u32, u32)>();
        let producers: Vec<_> = (0..PRODUCERS)
            .map(|p| {
                let tx = tx.clone();
                thread::spawn(move || {
                    for n in 0..ITEMS {
                        let mut item = (p, n);
                        loop {
                            match tx.try_send(item) {
                                Ok(()) => break,
                                Err(TrySendError::Full(back)) => {
                                    item = back;
                                    thread::yield_now();
                                }
                                Err(TrySendError::Closed(_)) => return,
                            }
                        }
                    }
                })
            })
            .collect();
        drop(tx);
        let mut next: BTreeMap<u32, u32> = BTreeMap::new();
        let mut total = 0;
        loop {
            match rx.try_recv() {
                Ok((p, n)) => {
                    let want = next.entry(p).or_default();
                    assert_eq!(n, *want, "producer {p}");
                    *want += 1;
                    total += 1;
                }
                Err(TryRecvError::Empty) => thread::park(),
                Err(TryRecvError::Closed) => break,
            }
        }
        for producer in producers {
            producer.join().unwrap();
        }
        assert_eq!(total, PRODUCERS * ITEMS);
    }

    #[test]
    fn a_capacity_outside_1_to_the_maximum_is_an_error() {
        assert_eq!(Ring::new(0).err().map(|e| e.requested()), Some(0));
        assert!(Ring::new(MAX_CAPACITY + 1).is_err());
        assert!(Ring::new(MAX_CAPACITY).is_ok());
    }
}
