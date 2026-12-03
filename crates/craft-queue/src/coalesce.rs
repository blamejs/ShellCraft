//! A queue over a fixed set of keys that keeps only the latest value of each key.

use std::cell::Cell;
use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, fence};

use crossbeam_queue::ArrayQueue;

use crate::signal::Signal;
use crate::{CapacityError, Counts, TryRecvError, Wake, check_capacity};

/// The settings a coalescing queue is built from: its number of keys and its consumer's wake.
///
/// The keys are `0..keys`. A value sent for a key that already has a value waiting replaces it,
/// and the replaced value is dropped and counted in [`Counts::replaced`]. The consumer gets the
/// keys in the order in which they first got a waiting value, each with its latest value. A send
/// never finds the queue full.
///
/// ```
/// use craft_queue::Coalesce;
///
/// let (tx, rx) = Coalesce::new(4)?.build::<&str>();
/// tx.send(2, "old")?;
/// tx.send(0, "first")?;
/// tx.send(2, "new")?;
/// assert_eq!(rx.try_iter().collect::<Vec<_>>(), [(2, "new"), (0, "first")]);
/// assert_eq!(rx.counts().replaced, 1);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone)]
pub struct Coalesce {
    keys: usize,
    wake: Option<Arc<dyn Wake>>,
}

impl Coalesce {
    /// A queue over the keys `0..keys`, without a wake.
    ///
    /// # Errors
    ///
    /// [`CapacityError`] when `keys` is 0 or above [`MAX_CAPACITY`](crate::MAX_CAPACITY).
    pub fn new(keys: usize) -> Result<Coalesce, CapacityError> {
        Ok(Coalesce { keys: check_capacity(keys)?, wake: None })
    }

    /// Sets the consumer's wake. After [`CoalesceConsumer::try_recv`] found the queue empty, the
    /// next send of a value for a key without a waiting value calls it, and so does the drop of
    /// the last producer.
    pub fn wake_consumer(mut self, wake: Arc<dyn Wake>) -> Coalesce {
        self.wake = Some(wake);
        self
    }

    /// Builds the queue. The producer can be cloned for more producers.
    pub fn build<T>(self) -> (CoalesceProducer<T>, CoalesceConsumer<T>) {
        let shared = Arc::new(Shared {
            values: (0..self.keys).map(|_| ArrayQueue::new(1)).collect(),
            waiting: ArrayQueue::new(self.keys),
            readable: Signal::new(self.wake),
            producers: AtomicUsize::new(1),
            consumer_alive: AtomicBool::new(true),
            replaced: AtomicU64::new(0),
        });
        (CoalesceProducer { shared: Arc::clone(&shared) }, CoalesceConsumer { shared, _one_thread: PhantomData })
    }
}

impl fmt::Debug for Coalesce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Coalesce").field("keys", &self.keys).field("wake", &self.wake.is_some()).finish()
    }
}

/// The state that the producers and the consumer of a coalescing queue share.
struct Shared<T> {
    /// The waiting value of each key: a queue of one.
    values: Box<[ArrayQueue<T>]>,
    /// The keys that have a waiting value, in the order they got it. A key is in it at most once.
    waiting: ArrayQueue<usize>,
    /// The consumer's side: it waits for a value.
    readable: Signal,
    producers: AtomicUsize,
    consumer_alive: AtomicBool,
    replaced: AtomicU64,
}

impl<T> Shared<T> {
    fn counts(&self) -> Counts {
        Counts { replaced: self.replaced.load(Ordering::Relaxed), ..Counts::default() }
    }

    /// Puts `value` in `slot`, the value queue of `key`, after the closed check. When the consumer
    /// dropped after that check, the value can land after the consumer's drop emptied the queue:
    /// the send then empties the queue itself. The consumer's drop and this send each issue a
    /// sequentially consistent fence between their two steps, so either the drop's drain finds the
    /// value or the send sees the drop. A send that replaces a value leaves that check to the send
    /// that put the first value in the slot, whose key the drain takes with the latest value.
    fn send_open(&self, key: usize, slot: &ArrayQueue<T>, value: T) {
        if slot.force_push(value).is_some() {
            // The key was already waiting, and the consumer takes this value in its place.
            self.replaced.fetch_add(1, Ordering::Relaxed);
            return;
        }
        // The key's value went from none to one, so the key is not in `waiting`, which has room for
        // every key.
        let _ = self.waiting.push(key);
        fence(Ordering::SeqCst);
        if !self.consumer_alive.load(Ordering::Relaxed) {
            self.drain();
            return;
        }
        self.readable.notify_fenced();
    }

    /// Takes the next waiting key and its value.
    fn take(&self) -> Option<(usize, T)> {
        while let Some(key) = self.waiting.pop() {
            // A key enters `waiting` after its value, and only the consumer takes values while it
            // lives, so the value is there.
            if let Some(value) = self.values.get(key).and_then(ArrayQueue::pop) {
                return Some((key, value));
            }
        }
        None
    }

    /// Drops every waiting key and value, once the consumer is gone.
    fn drain(&self) {
        while self.take().is_some() {}
    }
}

/// The sending side of a coalescing queue. Each clone is one more producer.
pub struct CoalesceProducer<T> {
    shared: Arc<Shared<T>>,
}

impl<T> CoalesceProducer<T> {
    /// Sends `value` for `key`. A value that waits for the key is replaced and dropped. A send that
    /// runs while the consumer is dropped can return `Ok`, and the value is then dropped.
    ///
    /// # Errors
    ///
    /// [`CoalesceError::UnknownKey`] with the value when `key` is not below the queue's number of
    /// keys, and [`CoalesceError::Closed`] with the value when the consumer is gone.
    pub fn send(&self, key: usize, value: T) -> Result<(), CoalesceError<T>> {
        let s = &*self.shared;
        if !s.consumer_alive.load(Ordering::Acquire) {
            return Err(CoalesceError::Closed(value));
        }
        let Some(slot) = s.values.get(key) else { return Err(CoalesceError::UnknownKey(value)) };
        s.send_open(key, slot, value);
        Ok(())
    }

    /// The number of keys, so the keys are `0..keys()`.
    pub fn keys(&self) -> usize {
        self.shared.values.len()
    }

    /// What the queue replaced so far.
    pub fn counts(&self) -> Counts {
        self.shared.counts()
    }

    /// Whether the consumer is gone, so that every send fails with [`CoalesceError::Closed`].
    pub fn is_closed(&self) -> bool {
        !self.shared.consumer_alive.load(Ordering::Acquire)
    }
}

impl<T> Clone for CoalesceProducer<T> {
    fn clone(&self) -> CoalesceProducer<T> {
        self.shared.producers.fetch_add(1, Ordering::Relaxed);
        CoalesceProducer { shared: Arc::clone(&self.shared) }
    }
}

impl<T> Drop for CoalesceProducer<T> {
    fn drop(&mut self) {
        if self.shared.producers.fetch_sub(1, Ordering::Release) == 1 {
            self.shared.readable.notify();
        }
    }
}

impl<T> fmt::Debug for CoalesceProducer<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoalesceProducer").field("keys", &self.keys()).finish()
    }
}

/// The receiving side of a coalescing queue. It is used from one thread at a time: it can move to
/// another thread, but it cannot be shared or cloned.
pub struct CoalesceConsumer<T> {
    shared: Arc<Shared<T>>,
    _one_thread: PhantomData<Cell<()>>,
}

impl<T> CoalesceConsumer<T> {
    /// Takes the key that has waited longest, with its latest value.
    ///
    /// When no key has a waiting value, the next send calls the consumer's wake, and so does the
    /// drop of the last producer.
    ///
    /// # Errors
    ///
    /// [`TryRecvError::Empty`] when no key has a waiting value, and [`TryRecvError::Closed`] when
    /// none has and every producer is gone.
    pub fn try_recv(&self) -> Result<(usize, T), TryRecvError> {
        let s = &*self.shared;
        if let Some(entry) = self.take() {
            return Ok(entry);
        }
        if s.readable.has_wake() {
            s.readable.arm();
            if let Some(entry) = self.take() {
                s.readable.disarm();
                return Ok(entry);
            }
        }
        if s.producers.load(Ordering::Acquire) == 0 {
            // The producers' last sends happened before their drops, so one more look finds them.
            return self.take().ok_or(TryRecvError::Closed);
        }
        Err(TryRecvError::Empty)
    }

    /// An iterator that takes keys and their values until no key has a waiting value.
    pub fn try_iter(&self) -> CoalesceIter<'_, T> {
        CoalesceIter { consumer: self }
    }

    /// The number of keys, so the keys are `0..keys()`.
    pub fn keys(&self) -> usize {
        self.shared.values.len()
    }

    /// How many keys have a waiting value now. A producer can add one at any time.
    pub fn len(&self) -> usize {
        self.shared.waiting.len()
    }

    /// Whether no key has a waiting value now. A producer can send one at any time.
    pub fn is_empty(&self) -> bool {
        self.shared.waiting.is_empty()
    }

    /// What the queue replaced so far.
    pub fn counts(&self) -> Counts {
        self.shared.counts()
    }

    /// Whether every producer is gone and no key has a waiting value.
    pub fn is_closed(&self) -> bool {
        self.shared.producers.load(Ordering::Acquire) == 0 && self.shared.waiting.is_empty()
    }

    /// The next waiting key and its value.
    fn take(&self) -> Option<(usize, T)> {
        self.shared.take()
    }
}

impl<T> Drop for CoalesceConsumer<T> {
    /// Closes the queue and drops the waiting values.
    fn drop(&mut self) {
        self.shared.consumer_alive.store(false, Ordering::Release);
        fence(Ordering::SeqCst);
        self.shared.drain();
    }
}

impl<T> fmt::Debug for CoalesceConsumer<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoalesceConsumer").field("keys", &self.keys()).field("len", &self.len()).finish()
    }
}

/// Takes keys and their values from a [`CoalesceConsumer`] until no key has a waiting value. Made
/// by [`CoalesceConsumer::try_iter`].
#[derive(Debug)]
pub struct CoalesceIter<'a, T> {
    consumer: &'a CoalesceConsumer<T>,
}

impl<T> Iterator for CoalesceIter<'_, T> {
    type Item = (usize, T);

    fn next(&mut self) -> Option<(usize, T)> {
        self.consumer.try_recv().ok()
    }
}

/// Why [`CoalesceProducer::send`] did not queue a value. The value comes back in the error.
#[derive(PartialEq, Eq)]
pub enum CoalesceError<T> {
    /// The key is not below the queue's number of keys.
    UnknownKey(T),
    /// The consumer is gone.
    Closed(T),
}

impl<T> CoalesceError<T> {
    /// The value that was not queued.
    pub fn into_inner(self) -> T {
        match self {
            CoalesceError::UnknownKey(value) | CoalesceError::Closed(value) => value,
        }
    }
}

impl<T> fmt::Debug for CoalesceError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoalesceError::UnknownKey(_) => f.write_str("UnknownKey(..)"),
            CoalesceError::Closed(_) => f.write_str("Closed(..)"),
        }
    }
}

impl<T> fmt::Display for CoalesceError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoalesceError::UnknownKey(_) => f.write_str("the key is not one of the queue's keys"),
            CoalesceError::Closed(_) => f.write_str("the queue's consumer is gone"),
        }
    }
}

impl<T> std::error::Error for CoalesceError<T> {}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;
    use crate::testing::{CountWake, ThreadWake};

    #[test]
    fn a_key_keeps_only_its_latest_value() {
        let (tx, rx) = Coalesce::new(2).unwrap().build::<u32>();
        for n in 1..=3 {
            tx.send(1, n).unwrap();
        }
        assert_eq!(rx.try_recv(), Ok((1, 3)));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(rx.counts().replaced, 2);
    }

    #[test]
    fn keys_come_out_in_the_order_they_got_a_waiting_value() {
        let (tx, rx) = Coalesce::new(3).unwrap().build::<char>();
        tx.send(2, 'a').unwrap();
        tx.send(0, 'b').unwrap();
        tx.send(2, 'c').unwrap();
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [(2, 'c'), (0, 'b')]);
        tx.send(2, 'd').unwrap();
        assert_eq!(rx.try_recv(), Ok((2, 'd')), "a key that was taken waits again with its next value");
    }

    #[test]
    fn a_key_outside_the_queue_is_refused_with_its_value() {
        let (tx, rx) = Coalesce::new(2).unwrap().build::<u32>();
        assert_eq!(tx.send(2, 9), Err(CoalesceError::UnknownKey(9)));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
    }

    #[test]
    fn a_consumer_that_found_the_queue_empty_is_woken_by_the_next_new_key_only() {
        let wake = Arc::new(CountWake::default());
        let (tx, rx) = Coalesce::new(2).unwrap().wake_consumer(wake.clone()).build::<u32>();
        tx.send(0, 1).unwrap();
        assert_eq!(wake.calls(), 0, "the consumer had not found the queue empty");
        assert_eq!(rx.try_recv(), Ok((0, 1)));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        tx.send(1, 2).unwrap();
        tx.send(1, 3).unwrap();
        assert_eq!(wake.calls(), 1);
        assert_eq!(rx.try_recv(), Ok((1, 3)));
    }

    #[test]
    fn the_queue_closes_when_either_side_is_gone() {
        let wake = Arc::new(CountWake::default());
        let (tx, rx) = Coalesce::new(2).unwrap().wake_consumer(wake.clone()).build::<u32>();
        let other = tx.clone();
        tx.send(0, 1).unwrap();
        drop(tx);
        assert_eq!(rx.try_recv(), Ok((0, 1)));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        drop(other);
        assert_eq!(wake.calls(), 1, "the drop of the last producer wakes the waiting consumer");
        assert_eq!(rx.try_recv(), Err(TryRecvError::Closed));
        let (tx, rx) = Coalesce::new(1).unwrap().build::<u32>();
        drop(rx);
        assert_eq!(tx.send(0, 5), Err(CoalesceError::Closed(5)));
    }

    #[test]
    fn a_value_queued_after_the_consumer_dropped_is_dropped_by_its_send() {
        struct Counted(Arc<AtomicUsize>);
        impl Drop for Counted {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let drops = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = Coalesce::new(2).unwrap().build::<Counted>();
        drop(rx);
        // The send passed the closed check before the drop and queues its value after it.
        let s = &*tx.shared;
        let slot = s.values.get(1).unwrap();
        s.send_open(1, slot, Counted(drops.clone()));
        assert!(slot.is_empty() && s.waiting.is_empty());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_consumer_on_another_thread_never_sees_a_key_go_back() {
        const KEYS: usize = 4;
        const VALUES: u32 = 20_000;
        let wake = Arc::new(ThreadWake::default());
        wake.bind();
        let (tx, rx) = Coalesce::new(KEYS).unwrap().wake_consumer(wake.clone()).build::<u32>();
        let producers: Vec<_> = (0..KEYS)
            .map(|key| {
                let tx = tx.clone();
                thread::spawn(move || {
                    for value in 1..=VALUES {
                        tx.send(key, value).unwrap();
                    }
                })
            })
            .collect();
        drop(tx);
        let mut latest = [0u32; KEYS];
        loop {
            match rx.try_recv() {
                Ok((key, value)) => {
                    assert!(value > latest[key], "key {key}: {value} after {}", latest[key]);
                    latest[key] = value;
                }
                Err(TryRecvError::Empty) => thread::park(),
                Err(TryRecvError::Closed) => break,
            }
        }
        for producer in producers {
            producer.join().unwrap();
        }
        assert_eq!(latest, [VALUES; KEYS], "every key ends with its last value");
    }
}
