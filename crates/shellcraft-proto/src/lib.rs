//! Receiver-side sequence tracking for screen damage.
//!
//! A receiver can tell whether a frame applies to the current screen before committing its
//! sequence number. Each session owns its own receiver state.

#[cfg(feature = "local-session")]
pub mod session;
pub mod wire;

/// The identity and prerequisite of a screen frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScreenFrame {
    /// A complete visible screen, independent of any earlier frame.
    Keyframe { sequence: u64 },
    /// A set of changes to the screen established by `base`.
    Delta { sequence: u64, base: u64 },
}

/// What to do with an incoming screen frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[must_use]
pub enum FrameDisposition {
    /// The frame can be applied.
    Apply,
    /// The current screen is already at this sequence or a newer one.
    IgnoreStale,
    /// The current screen cannot serve as the delta's base.
    RequestKeyframe,
}

/// The last successfully applied frame in one session.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScreenSequence {
    applied: Option<u64>,
}

impl ScreenSequence {
    /// Starts a receiver with no screen. Start a new receiver when the sender resets its sequence.
    pub const fn new() -> Self {
        Self { applied: None }
    }

    /// The last frame that the receiver applied, if any.
    pub const fn applied(self) -> Option<u64> {
        self.applied
    }

    /// Checks a frame without changing the applied sequence.
    ///
    /// A newer keyframe can replace the displayed screen. A delta can skip sequence numbers if
    /// the producer coalesced changes relative to the current base. A stale frame is ignored
    /// before its base is considered, so delayed delivery does not trigger needless recovery.
    pub fn inspect(self, frame: ScreenFrame) -> FrameDisposition {
        let (sequence, base) = match frame {
            ScreenFrame::Keyframe { sequence } => (sequence, None),
            ScreenFrame::Delta { sequence, base } => (sequence, Some(base)),
        };
        if self.applied.is_some_and(|applied| sequence <= applied) {
            return FrameDisposition::IgnoreStale;
        }
        if base.is_some_and(|base| self.applied != Some(base)) {
            return FrameDisposition::RequestKeyframe;
        }
        FrameDisposition::Apply
    }

    /// Records a frame after the caller successfully applies it to the screen.
    ///
    /// The caller inspects before applying and commits only after application succeeds. Invalid
    /// deltas and stale frames leave the current sequence unchanged.
    pub fn commit(&mut self, frame: ScreenFrame) -> FrameDisposition {
        let disposition = self.inspect(frame);
        if disposition == FrameDisposition::Apply {
            let sequence = match frame {
                ScreenFrame::Keyframe { sequence } | ScreenFrame::Delta { sequence, .. } => sequence,
            };
            self.applied = Some(sequence);
        }
        disposition
    }
}
