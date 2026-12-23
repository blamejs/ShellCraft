//! The bound on the requests a vault's Durable Object serves at once.
//!
//! A Durable Object runs one event at a time, and requests to it wait at each `await` that leaves
//! its own storage, such as reading a request body. [`Gate`] counts the requests inside the object
//! and admits at most [`MAX_WAITING`]; the object answers the next one with 429 and a
//! `Retry-After`, so a flood to one vault holds a bounded amount of memory.

use std::cell::Cell;

/// The most requests one vault's object holds at once.
pub const MAX_WAITING: usize = 64;

/// The seconds a refused client waits before it tries again.
pub const RETRY_AFTER_SECS: u32 = 1;

/// Counts the requests inside one object.
#[derive(Debug, Default)]
pub struct Gate {
    inside: Cell<usize>,
}

impl Gate {
    /// A gate with no request inside.
    pub fn new() -> Self {
        Self::default()
    }

    /// A pass for one more request, or `None` when [`MAX_WAITING`] are inside. The request
    /// leaves when the pass is dropped.
    pub fn enter(&self) -> Option<Pass<'_>> {
        let inside = self.inside.get();
        if inside >= MAX_WAITING {
            return None;
        }
        self.inside.set(inside + 1);
        Some(Pass { gate: self })
    }

    /// The number of requests inside.
    pub fn inside(&self) -> usize {
        self.inside.get()
    }
}

/// One request inside a [`Gate`].
#[derive(Debug)]
pub struct Pass<'a> {
    gate: &'a Gate,
}

impl Drop for Pass<'_> {
    fn drop(&mut self) {
        self.gate.inside.set(self.gate.inside.get().saturating_sub(1));
    }
}
