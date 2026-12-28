//! Bounded storage with single-attempt slot reservations.

use std::sync::atomic::{AtomicU64, Ordering, fence};

use atomicbox::AtomicOptionBox;

const CLOSING: u64 = 1 << 63;
const DRAIN_ALLOWED: u64 = 1 << 62;
const CLOSE_FLAGS: u64 = CLOSING | DRAIN_ALLOWED;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Contended {
    Occupied,
    Released,
}

pub(crate) enum QueueStatus {
    Open,
    AnnouncingClose,
    Draining,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PushError<T> {
    Full(T),
    Contended(T, Contended),
    Closed(T),
}

/// The box belongs to the slot for its lifetime. A caller takes ownership for one attempt and
/// puts it back before returning. Peers that meet a reserved slot return immediately.
pub(crate) struct Slot<T>(AtomicOptionBox<Option<T>>);

impl<T> Slot<T> {
    pub(crate) fn new() -> Self {
        Self(AtomicOptionBox::new(Some(Box::new(None))))
    }

    pub(crate) fn reserve(&self) -> Result<Reservation<'_, T>, Contended> {
        let value = self.0.swap(None, Ordering::AcqRel).ok_or(Contended::Occupied)?;
        Ok(Reservation { slot: self, value: Some(value) })
    }

    pub(crate) fn discard(&self) {
        if let Ok(mut reserved) = self.reserve() {
            let value = reserved.take();
            drop(reserved);
            drop(value);
        }
    }
}

/// Discards available slot values on the closing consumer. A reservation stays with its
/// owner, which discards its own slot on release if it missed the closing scan.
pub(crate) fn discard_slots<T>(slots: &[Slot<T>]) {
    let mut remainder = RemainingSlots(slots.iter());
    remainder.discard();
}

struct RemainingSlots<'a, T>(std::slice::Iter<'a, Slot<T>>);

impl<T> RemainingSlots<'_, T> {
    fn discard(&mut self) {
        for slot in self.0.by_ref() {
            slot.discard();
        }
    }
}

impl<T> Drop for RemainingSlots<'_, T> {
    fn drop(&mut self) {
        self.discard();
    }
}

struct CompleteClose<'a, F: FnOnce()> {
    state: &'a AtomicU64,
    discard: Option<F>,
}

impl<F: FnOnce()> Drop for CompleteClose<'_, F> {
    fn drop(&mut self) {
        self.state.fetch_or(DRAIN_ALLOWED, Ordering::AcqRel);
        fence(Ordering::SeqCst);
        if let Some(discard) = self.discard.take() {
            discard();
        }
    }
}

pub(crate) struct Reservation<'a, T> {
    slot: &'a Slot<T>,
    value: Option<Box<Option<T>>>,
}

impl<T> Reservation<'_, T> {
    pub(crate) fn get(&self) -> Option<&T> {
        self.value.as_deref().and_then(Option::as_ref)
    }

    pub(crate) fn take(&mut self) -> Option<T> {
        self.value.as_deref_mut().and_then(Option::take)
    }

    pub(crate) fn replace(&mut self, item: T) -> Option<T> {
        self.value.as_deref_mut().and_then(|value| value.replace(item))
    }
}

impl<T> Drop for Reservation<'_, T> {
    fn drop(&mut self) {
        // No other caller can publish a box while this reservation owns the slot's only box.
        drop(self.slot.0.swap(self.value.take(), Ordering::AcqRel));
    }
}

pub(crate) struct Queue<T> {
    state: AtomicU64,
    slots: Box<[Slot<T>]>,
}

#[derive(Clone, Copy)]
struct State {
    head: usize,
    len: usize,
    flags: u64,
}

impl State {
    fn from_word(word: u64) -> Self {
        Self { head: ((word & !CLOSE_FLAGS) >> 32) as usize, len: (word as u32) as usize, flags: word & CLOSE_FLAGS }
    }

    fn word(self) -> u64 {
        self.flags | ((self.head as u64) << 32) | self.len as u64
    }
}

impl<T> Queue<T> {
    pub(crate) fn new(capacity: usize) -> Self {
        Self { state: AtomicU64::new(0), slots: (0..capacity).map(|_| Slot::new()).collect() }
    }

    pub(crate) fn capacity(&self) -> usize {
        self.slots.len()
    }

    pub(crate) fn len(&self) -> usize {
        let state = State::from_word(self.state.load(Ordering::Acquire));
        if state.flags & CLOSING == 0 { state.len } else { 0 }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.state.load(Ordering::Acquire) & CLOSING != 0
    }

    /// Stops new publications before waking blocked producers. Cleanup starts only after the wake.
    ///
    /// The consumer scans available slots once. An in-flight publisher reclaims its own slot on
    /// release if the close crossed its publication or if the scan could not acquire that slot.
    pub(crate) fn close(&self, wake: impl FnOnce(), discard: impl FnOnce()) {
        self.state.fetch_or(CLOSING, Ordering::AcqRel);
        let _complete = CompleteClose { state: &self.state, discard: Some(discard) };
        wake();
    }

    pub(crate) fn status(&self) -> QueueStatus {
        match self.state.load(Ordering::Acquire) & CLOSE_FLAGS {
            0 => QueueStatus::Open,
            CLOSING => QueueStatus::AnnouncingClose,
            _ => QueueStatus::Draining,
        }
    }

    pub(crate) fn discard(&self) {
        discard_slots(&self.slots);
    }

    pub(crate) fn push(&self, item: T, drop_oldest: bool) -> Result<Option<T>, PushError<T>> {
        let snapshot = self.state.load(Ordering::Acquire);
        let state = State::from_word(snapshot);
        if state.flags & CLOSING != 0 {
            return Err(PushError::Closed(item));
        }
        let full = state.len == self.capacity();
        if full && !drop_oldest {
            return Err(PushError::Full(item));
        }
        let index = self.wrap(state.head + state.len);
        let slot = &self.slots[index];
        let mut reserved = match slot.reserve() {
            Ok(reserved) => reserved,
            Err(contended) => return Err(PushError::Contended(item, contended)),
        };
        let next = if full { State { head: self.wrap(state.head + 1), ..state } } else { State { len: state.len + 1, ..state } };
        let result = if self.commit(snapshot, next).is_ok() {
            Ok(reserved.replace(item))
        } else if self.is_closed() {
            Err(PushError::Closed(item))
        } else {
            Err(PushError::Contended(item, Contended::Released))
        };
        self.finish_publication(reserved);
        result
    }

    pub(crate) fn finish_publication(&self, reserved: Reservation<'_, T>) {
        let slot = reserved.slot;
        drop(reserved);
        if matches!(self.status(), QueueStatus::Draining) {
            slot.discard();
        }
    }

    pub(crate) fn pop(&self) -> Result<Option<T>, Contended> {
        self.pop_with(|_| Ok(())).map(|entry| entry.map(|(value, ())| value))
    }

    /// Allows the caller to reserve associated state before removing the oldest item. If either
    /// reservation fails, both remain available to the next attempt.
    pub(crate) fn pop_with<U>(&self, reserve: impl FnOnce(&T) -> Result<U, Contended>) -> Result<Option<(T, U)>, Contended> {
        let snapshot = self.state.load(Ordering::Acquire);
        let state = State::from_word(snapshot);
        if state.len == 0 || state.flags & CLOSING != 0 {
            return Ok(None);
        }
        let mut slot = self.slots[state.head].reserve()?;
        let value = slot.get().ok_or(Contended::Released)?;
        let extra = reserve(value).map_err(|_| Contended::Released)?;
        let next = State { head: self.wrap(state.head + 1), len: state.len - 1, ..state };
        self.commit(snapshot, next)?;
        let value = slot.take().ok_or(Contended::Released)?;
        Ok(Some((value, extra)))
    }

    fn wrap(&self, index: usize) -> usize {
        if index < self.capacity() { index } else { index - self.capacity() }
    }

    fn commit(&self, snapshot: u64, next: State) -> Result<(), Contended> {
        // A snapshot that recurs before reserving the slot describes the current queue just as
        // well as the earlier one. After reservation, a change cannot cycle back: the head would
        // have to advance across the reserved slot, or the length would have to decrease without
        // advancing the head. Every head advance requires the operation to acquire that slot.
        self.state.compare_exchange(snapshot, next.word(), Ordering::AcqRel, Ordering::Acquire).map(|_| ()).map_err(|_| Contended::Released)
    }

    #[cfg(test)]
    pub(crate) fn reserve_committed_push(&self) -> Reservation<'_, T> {
        let snapshot = self.state.load(Ordering::Acquire);
        let state = State::from_word(snapshot);
        assert!(state.len < self.capacity() && state.flags == 0);
        let slot = self.slots[self.wrap(state.head + state.len)].reserve().unwrap();
        self.commit(snapshot, State { len: state.len + 1, ..state }).unwrap();
        slot
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;

    use super::*;

    #[test]
    fn a_parked_slot_prevents_the_head_from_cycling_or_losing_the_oldest_value() {
        let queue = Queue::new(3);
        assert_eq!(queue.push("first", false), Ok(None));
        assert_eq!(queue.push("second", false), Ok(None));
        let original = queue.state.load(Ordering::Acquire);
        thread::scope(|scope| {
            let (ready_tx, ready_rx) = mpsc::channel();
            let (resume_tx, resume_rx) = mpsc::channel();
            let queue = &queue;
            let parked = scope.spawn(move || {
                let slot = queue.slots[0].reserve().unwrap();
                ready_tx.send(()).unwrap();
                resume_rx.recv().unwrap();
                let next = State { head: 1, len: 1, flags: 0 };
                assert_eq!(queue.commit(original, next), Err(Contended::Released));
                assert_eq!(slot.get(), Some(&"first"));
            });
            ready_rx.recv().unwrap();
            // Independent work can fill the vacant tail, but nobody can advance past the head.
            assert_eq!(queue.push("third", false), Ok(None));
            for _ in 0..queue.capacity() {
                assert_eq!(queue.push("retry", true), Err(PushError::Contended("retry", Contended::Occupied)));
                assert_eq!(queue.pop(), Err(Contended::Occupied));
            }
            assert_ne!(queue.state.load(Ordering::Acquire), original);
            resume_tx.send(()).unwrap();
            parked.join().unwrap();
        });
        assert_eq!(queue.push("retry", true), Ok(Some("first")));
        assert_eq!(queue.pop(), Ok(Some("second")));
        assert_eq!(queue.pop(), Ok(Some("third")));
        assert_eq!(queue.pop(), Ok(Some("retry")));
    }
}
