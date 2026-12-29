//! ShellCraft runtime identity and lifecycle records.
//!
//! A terminal session keeps its identity across UI detach and host recovery. Once it ends, a fresh
//! shell has its own lifecycle. The runtime owns host selection and submits events in order.

#[cfg(feature = "palette-import")]
pub mod terminal_palette;

use std::fmt;
use std::str::FromStr;

use uuid::Uuid;

/// The identity of one terminal session, independent of its host and UI attachments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId(Uuid);

impl SessionId {
    /// Wraps the UUID assigned when the session is created.
    pub const fn from_uuid(uuid: Uuid) -> Self {
        Self(uuid)
    }

    /// Returns the underlying UUID.
    pub const fn as_uuid(&self) -> &Uuid {
        &self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl FromStr for SessionId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.parse().map(Self)
    }
}

/// The current runtime phase of a terminal session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPhase {
    /// The runtime is starting a host for the new session.
    Starting,
    /// A host is serving the session.
    Live,
    /// The runtime is replacing the host for a session that can keep running.
    Recovering,
    /// The session ended with the recorded outcome.
    Ended(SessionEnd),
}

/// The outcome of an ended terminal session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEnd {
    /// The terminal process exited. Its status code can be unavailable.
    ProcessExited { code: Option<i32> },
    /// The host could not start or the session lost its host without a way to recover.
    HostUnavailable,
}

/// A runtime observation for a specific terminal session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEvent {
    /// The host for the initial launch is ready.
    HostStarted,
    /// The runtime began host recovery after confirming the shell can survive it.
    RecoveryStarted,
    /// The replacement host is ready to serve the existing session.
    HostRecovered,
    /// The terminal session ended.
    Ended(SessionEnd),
}

/// The disposition of a lifecycle observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTransition {
    /// The observation changed the phase.
    Changed,
    /// The observation restated the current phase or terminal outcome.
    Unchanged,
    /// The current phase cannot accept this observation.
    Invalid,
}

/// One terminal session's identity and runtime phase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLifecycle {
    id: SessionId,
    phase: SessionPhase,
}

impl SessionLifecycle {
    /// Records a newly starting session.
    pub const fn new(id: SessionId) -> Self {
        Self { id, phase: SessionPhase::Starting }
    }

    /// Returns the same identity throughout the session's lifetime.
    pub const fn id(&self) -> SessionId {
        self.id
    }

    /// Returns the current phase and its outcome if the session ended.
    pub const fn phase(&self) -> SessionPhase {
        self.phase
    }

    /// Applies an observation from the runtime in delivery order.
    ///
    /// The runtime filters events from replaced hosts before calling this method. UI attachments
    /// are independent of this phase. Once ended, the first terminal outcome is final.
    #[must_use]
    pub fn apply(&mut self, event: SessionEvent) -> SessionTransition {
        let next = match (self.phase, event) {
            (SessionPhase::Ended(current), SessionEvent::Ended(repeated)) if current == repeated => {
                return SessionTransition::Unchanged;
            }
            (SessionPhase::Ended(_), _) => return SessionTransition::Invalid,
            (_, SessionEvent::Ended(reason)) => SessionPhase::Ended(reason),
            (SessionPhase::Starting, SessionEvent::HostStarted) | (SessionPhase::Recovering, SessionEvent::HostRecovered) => SessionPhase::Live,
            (SessionPhase::Live, SessionEvent::RecoveryStarted) => SessionPhase::Recovering,
            (SessionPhase::Live, SessionEvent::HostStarted | SessionEvent::HostRecovered)
            | (SessionPhase::Recovering, SessionEvent::RecoveryStarted) => {
                return SessionTransition::Unchanged;
            }
            _ => return SessionTransition::Invalid,
        };
        self.phase = next;
        SessionTransition::Changed
    }
}
