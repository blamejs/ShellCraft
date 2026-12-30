//! A pool of reusable slots that one producer fills and several consumers then read.

use std::fmt;
use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering, fence};

use crate::signal::Signal;
use crate::{CapacityError, Wake, check_capacity};

/// The settings a [`SlotPool`] is built from: its number of slots and its producer's wake.
///
/// ```
/// use craft_queue::{Pool, Ring};
///
/// let mut pool = Pool::new(2)?.build(|| vec![0u8; 4]);
/// let (first, first_rx) = Ring::new(4)?.single_producer();
/// let (second, second_rx) = Ring::new(4)?.single_producer();
/// let Some(slot) = pool.try_fill(|bytes| {
///     bytes.copy_from_slice(b"text");
///     Ok::<(), std::io::Error>(())
/// })?
/// else {
///     return Ok(());
/// };
/// first.try_send(slot.clone())?;
/// second.try_send(slot)?;
/// assert_eq!(&first_rx.try_recv()?[..], b"text");
/// assert_eq!(pool.free(), 1, "the second ring's handle still holds the slot");
/// drop(second_rx.try_recv()?);
/// assert_eq!(pool.free(), 2);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone)]
pub struct Pool {
    slots: usize,
    wake: Option<Arc<dyn Wake>>,
}

impl Pool {
    /// A pool of `slots` slots, without a wake.
    ///
    /// # Errors
    ///
    /// [`CapacityError`] when `slots` is 0 or above [`MAX_CAPACITY`](crate::MAX_CAPACITY).
    pub fn new(slots: usize) -> Result<Pool, CapacityError> {
        Ok(Pool { slots: check_capacity(slots)?, wake: None })
    }

    /// Sets the producer's wake. After [`SlotPool::try_fill`] found no free slot, the release of
    /// the next slot calls it.
    pub fn wake(mut self, wake: Arc<dyn Wake>) -> Pool {
        self.wake = Some(wake);
        self
    }

    /// Builds the pool. `init` gives each slot its first value.
    pub fn build<T>(self, mut init: impl FnMut() -> T) -> SlotPool<T> {
        let free = FreeSlots::new(self.slots);
        SlotPool {
            slots: (0..self.slots).map(|_| Arc::new(init())).collect(),
            shared: Arc::new(PoolShared { free, handles: (0..self.slots).map(|_| AtomicUsize::new(0)).collect(), freed: Signal::new(self.wake) }),
        }
    }
}

impl fmt::Debug for Pool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pool").field("slots", &self.slots).field("wake", &self.wake.is_some()).finish()
    }
}

/// The slots of a pool, held by the one producer that fills them.
///
/// [`SlotPool::try_fill`] gives the producer a free slot to change and returns a [`SlotRef`] to it.
/// Clones of the handle can sit on several rings and be read by several consumers at the same
/// time. The slot returns to the pool when its last handle is dropped. It keeps its value, so the
/// next fill of the slot changes that value in place: a buffer keeps its allocation.
/// The filling owner can scan the preallocated free-slot bitmap while releases publish their own
/// bits independently. A release that has not yet published a bit does not delay another slot.
pub struct SlotPool<T> {
    slots: Box<[Arc<T>]>,
    shared: Arc<PoolShared>,
}

/// The state that a pool and the handles to its slots share.
struct PoolShared {
    /// The indexes of the free slots.
    free: FreeSlots,
    /// The number of live handles to each slot.
    handles: Box<[AtomicUsize]>,
    /// The producer's side: it waits for a free slot.
    freed: Signal,
}

impl<T> SlotPool<T> {
    /// Takes a free slot, lets `fill` change its value, and returns the first handle to the slot.
    ///
    /// `fill` gets the value the slot held when its last handle was dropped, or the value from the
    /// pool's `init` the first time. `Ok(None)` means that no slot is free; when the pool has a
    /// wake, the release of the next slot calls it.
    ///
    /// # Errors
    ///
    /// The error that `fill` returned. The slot goes back to the pool, as it does when `fill`
    /// panics.
    pub fn try_fill<E>(&mut self, fill: impl FnOnce(&mut T) -> Result<(), E>) -> Result<Option<SlotRef<T>>, E> {
        let Some(index) = self.take_free() else { return Ok(None) };
        // Puts the index back when `fill` fails or panics.
        let taken = Taken { free: &self.shared.free, index: Some(index) };
        let (Some(slot), Some(handles)) = (self.slots.get_mut(index), self.shared.handles.get(index)) else { return Ok(None) };
        // A free slot has no handle left, so this pool holds its only reference: `SlotRef` drops its
        // reference to the value before it releases the slot, and no `Weak` is handed out.
        let Some(value) = Arc::get_mut(slot) else {
            debug_assert!(false, "a free slot still has a reference to its value");
            return Ok(None);
        };
        fill(value)?;
        taken.keep();
        handles.store(1, Ordering::Relaxed);
        Ok(Some(SlotRef { value: Arc::clone(slot), release: Release { pool: Arc::clone(&self.shared), index } }))
    }

    /// The number of slots in the pool.
    pub fn slots(&self) -> usize {
        self.slots.len()
    }

    /// How many slots are free now. A consumer can release one at any time.
    pub fn free(&self) -> usize {
        self.shared.free.len()
    }

    /// A free slot's index. When there is none and the pool has a wake, it announces the wait and
    /// looks once more.
    fn take_free(&self) -> Option<usize> {
        let free = &self.shared.free;
        if let Some(index) = free.take() {
            return Some(index);
        }
        if !self.shared.freed.has_wake() {
            return None;
        }
        self.shared.freed.arm();
        let index = free.take()?;
        self.shared.freed.disarm();
        Some(index)
    }
}

impl<T> fmt::Debug for SlotPool<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlotPool").field("slots", &self.slots()).field("free", &self.free()).finish()
    }
}

/// A handle to a filled slot of a [`SlotPool`]. It reads the slot's value through `Deref`.
///
/// Each clone is one more handle. The slot returns to its pool when the last handle is dropped. A
/// handle that outlives its pool keeps the value, and the value is dropped with the last handle.
pub struct SlotRef<T> {
    // The fields drop in the order they are declared: the handle's reference to the value is gone
    // before `release` can put the slot back, so the producer that takes the slot next holds the
    // only reference to it.
    value: Arc<T>,
    release: Release,
}

impl<T> Clone for SlotRef<T> {
    fn clone(&self) -> SlotRef<T> {
        if let Some(handles) = self.release.pool.handles.get(self.release.index) {
            handles.fetch_add(1, Ordering::Relaxed);
        }
        SlotRef { value: Arc::clone(&self.value), release: Release { pool: Arc::clone(&self.release.pool), index: self.release.index } }
    }
}

impl<T> Deref for SlotRef<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T: fmt::Debug> fmt::Debug for SlotRef<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SlotRef").field(&*self.value).finish()
    }
}

/// Puts a slot back in its pool when the last handle to it is dropped.
struct Release {
    pool: Arc<PoolShared>,
    index: usize,
}

impl Drop for Release {
    fn drop(&mut self) {
        let Some(handles) = self.pool.handles.get(self.index) else { return };
        if handles.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        fence(Ordering::Acquire);
        self.pool.free.release(self.index);
        self.pool.freed.notify();
    }
}

/// A slot index taken from the free list while its fill runs. It goes back to the free list when
/// the guard drops, unless [`Taken::keep`] was called.
struct Taken<'a> {
    free: &'a FreeSlots,
    index: Option<usize>,
}

impl Taken<'_> {
    /// Keeps the slot out of the free list.
    fn keep(mut self) {
        self.index = None;
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        if let Some(index) = self.index.take() {
            self.free.release(index);
        }
    }
}

const SLOTS_PER_WORD: usize = usize::BITS as usize;

/// Only the pool owner takes slots. Other threads publish returned slots with one atomic OR.
enum FreeSlots {
    /// One bitmap fits inline, and its value answers the empty check.
    Word(AtomicUsize),
    /// The count lets an empty pool skip a scan of multiple words.
    Words { words: Box<[AtomicUsize]>, count: AtomicUsize },
}

impl FreeSlots {
    fn new(slots: usize) -> Self {
        let word = |used| AtomicUsize::new(usize::MAX >> (SLOTS_PER_WORD - used));
        if slots <= SLOTS_PER_WORD {
            return Self::Word(word(slots));
        }
        let words = (0..slots.div_ceil(SLOTS_PER_WORD)).map(|index| word((slots - index * SLOTS_PER_WORD).min(SLOTS_PER_WORD))).collect();
        Self::Words { words, count: AtomicUsize::new(slots) }
    }

    fn take(&self) -> Option<usize> {
        match self {
            Self::Word(word) => Self::take_word(word),
            Self::Words { words, count } => {
                if count.load(Ordering::Relaxed) == 0 {
                    return None;
                }
                let (index, bit) = words.iter().enumerate().find_map(|(index, word)| Self::take_word(word).map(|bit| (index, bit)))?;
                count.fetch_sub(1, Ordering::Relaxed);
                Some(index * SLOTS_PER_WORD + bit)
            }
        }
    }

    fn take_word(word: &AtomicUsize) -> Option<usize> {
        let free = word.load(Ordering::Acquire);
        if free == 0 {
            return None;
        }
        let bit = free.trailing_zeros() as usize;
        // No other caller clears bits. Retain any other bits returned after the load.
        word.fetch_and(!(1_usize << bit), Ordering::AcqRel);
        Some(bit)
    }

    fn release(&self, index: usize) {
        let word = match self {
            Self::Word(word) => word,
            Self::Words { words, count } => {
                // Publish the count before the bit, so a successful take cannot underflow the count.
                count.fetch_add(1, Ordering::Relaxed);
                &words[index / SLOTS_PER_WORD]
            }
        };
        word.fetch_or(1 << (index % SLOTS_PER_WORD), Ordering::Release);
    }

    fn len(&self) -> usize {
        let count = |word: &AtomicUsize| word.load(Ordering::Acquire).count_ones() as usize;
        match self {
            Self::Word(word) => count(word),
            Self::Words { words, .. } => words.iter().map(count).sum(),
        }
    }
}

#[cfg(test)]
mod free_slot_tests {
    use super::*;

    #[test]
    fn an_in_progress_release_does_not_prevent_taking_another_slot() {
        let free = FreeSlots::new(SLOTS_PER_WORD + 1);
        let FreeSlots::Words { words, count } = &free else { panic!("the pool should hold more than one word of slots") };
        let taken: Vec<_> = std::iter::from_fn(|| free.take()).collect();
        assert_eq!(taken.len(), SLOTS_PER_WORD + 1);
        let first = taken[0];
        let later = taken[SLOTS_PER_WORD];

        // Pause the first release after updating the count but before publishing its bit.
        count.fetch_add(1, Ordering::Relaxed);
        assert_eq!(free.len(), 0);
        free.release(later);
        assert_eq!(free.take(), Some(later));
        assert_eq!(free.take(), None);
        words[first / SLOTS_PER_WORD].fetch_or(1 << (first % SLOTS_PER_WORD), Ordering::Release);

        assert_eq!(free.take(), Some(first));
        assert_eq!(free.len(), 0);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::thread;

    use super::*;
    use crate::testing::{CountWake, ThreadWake};
    use crate::{Ring, TryRecvError};

    fn fill_with(value: u32) -> impl FnOnce(&mut u32) -> Result<(), ()> {
        move |slot| {
            *slot = value;
            Ok(())
        }
    }

    #[test]
    fn a_slot_on_two_rings_returns_to_the_pool_after_both_handles_drop() {
        let mut pool = Pool::new(1).unwrap().build(|| 0u32);
        let (first, first_rx) = Ring::new(1).unwrap().single_producer();
        let (second, second_rx) = Ring::new(1).unwrap().single_producer();
        let slot = pool.try_fill(fill_with(7)).unwrap().unwrap();
        first.try_send(slot.clone()).unwrap();
        second.try_send(slot).unwrap();
        assert!(pool.try_fill(fill_with(8)).unwrap().is_none());
        assert_eq!(*first_rx.try_recv().unwrap(), 7);
        assert_eq!(pool.free(), 0, "the second ring's handle still holds the slot");
        assert!(pool.try_fill(fill_with(8)).unwrap().is_none());
        assert_eq!(*second_rx.try_recv().unwrap(), 7);
        assert_eq!(pool.free(), 1);
        assert_eq!(*pool.try_fill(fill_with(8)).unwrap().unwrap(), 8);
    }

    #[test]
    fn a_producer_that_found_no_free_slot_is_woken_when_the_last_handle_drops() {
        let wake = Arc::new(CountWake::default());
        let mut pool = Pool::new(1).unwrap().wake(wake.clone()).build(|| 0u32);
        let first = pool.try_fill(fill_with(1)).unwrap().unwrap();
        let second = first.clone();
        drop(first);
        assert_eq!(wake.calls(), 0, "the producer had not found the pool empty");
        assert!(pool.try_fill(fill_with(2)).unwrap().is_none());
        assert_eq!(wake.calls(), 0);
        drop(second);
        assert_eq!(wake.calls(), 1);
        assert!(pool.try_fill(fill_with(2)).unwrap().is_some());
    }

    #[test]
    fn a_failed_fill_returns_the_slot_and_the_error() {
        let mut pool = Pool::new(1).unwrap().build(|| 0u32);
        assert_eq!(pool.try_fill(|_| Err("no data")).map(|slot| slot.is_some()), Err("no data"));
        assert_eq!(pool.free(), 1);
        assert!(pool.try_fill(fill_with(3)).unwrap().is_some());
    }

    #[test]
    fn a_fill_that_panics_returns_the_slot() {
        let mut pool = Pool::new(1).unwrap().build(|| 0u32);
        let fill =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pool.try_fill(|_| -> Result<(), ()> { panic!("the fill failed") }).map(drop)));
        assert!(fill.is_err());
        assert_eq!(pool.free(), 1);
        assert!(pool.try_fill(fill_with(3)).unwrap().is_some());
    }

    #[test]
    fn readers_on_other_threads_see_whole_fills_in_order() {
        const ROUNDS: u32 = 2_000;
        let producer_wake = Arc::new(ThreadWake::default());
        producer_wake.bind();
        let mut pool = Pool::new(2).unwrap().wake(producer_wake.clone()).build(|| vec![0u32; 256]);
        let mut senders = Vec::new();
        let mut readers = Vec::new();
        for _ in 0..2 {
            let wake = Arc::new(ThreadWake::default());
            // Each slot is on each ring at most once, so a ring as large as the pool never refuses.
            let (tx, rx) = Ring::new(2).unwrap().wake_consumer(wake.clone()).single_producer::<SlotRef<Vec<u32>>>();
            senders.push(tx);
            readers.push(thread::spawn(move || {
                wake.bind();
                let mut expected = 0;
                loop {
                    match rx.try_recv() {
                        Ok(slot) => {
                            assert_eq!(slot.len(), 256);
                            assert!(slot.iter().all(|v| *v == expected), "round {expected}");
                            expected += 1;
                        }
                        Err(TryRecvError::Empty | TryRecvError::Contended) => thread::park(),
                        Err(TryRecvError::Closed) => return expected,
                    }
                }
            }));
        }
        for round in 0..ROUNDS {
            let slot = loop {
                let fill = |values: &mut Vec<u32>| {
                    values.fill(round);
                    Ok::<(), ()>(())
                };
                match pool.try_fill(fill).unwrap() {
                    Some(slot) => break slot,
                    None => thread::park(),
                }
            };
            for tx in &senders {
                let mut copy = slot.clone();
                loop {
                    match tx.try_send(copy) {
                        Ok(()) => break,
                        Err(crate::TrySendError::Contended(back)) => {
                            copy = back;
                            thread::yield_now();
                        }
                        Err(error) => panic!("unexpected pooled send error: {error}"),
                    }
                }
            }
        }
        drop(senders);
        for reader in readers {
            assert_eq!(reader.join().unwrap(), ROUNDS);
        }
        assert_eq!(pool.free(), 2);
    }

    #[test]
    fn handles_outlive_their_pool() {
        struct Counted(Arc<AtomicUsize>);
        impl Drop for Counted {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let drops = Arc::new(AtomicUsize::new(0));
        let mut pool = Pool::new(2).unwrap().build(|| Counted(drops.clone()));
        let slot = pool.try_fill(|_| Ok::<(), ()>(())).unwrap().unwrap();
        drop(pool);
        assert_eq!(drops.load(Ordering::SeqCst), 1, "the free slot's value goes with the pool");
        assert!(Arc::ptr_eq(&slot.0, &drops));
        drop(slot);
        assert_eq!(drops.load(Ordering::SeqCst), 2);
    }
}
