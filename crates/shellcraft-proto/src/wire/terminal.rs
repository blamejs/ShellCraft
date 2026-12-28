//! Fixed-size payloads for attaching and tracking a local terminal session.

use std::fmt;
use std::num::NonZeroU32;

use crate::session::{ScreenSize, SessionEnd, SessionPhase};

/// The maximum visible size accepted for an initial native terminal attachment.
pub const MAX_NATIVE_SCREEN: ScreenSize = ScreenSize { columns: 512, rows: 256 };

/// Checks the native daemon's viewport bound. The daemon and its client use the same limit.
pub const fn supports_native_size(size: ScreenSize) -> bool {
    size.columns > 0 && size.rows > 0 && size.columns <= MAX_NATIVE_SCREEN.columns && size.rows <= MAX_NATIVE_SCREEN.rows
}

/// The session UUID sent when attaching to an authenticated local transport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Attach {
    /// The UUID in its standard 16-byte order.
    pub session_id: [u8; 16],
}

impl Attach {
    /// Encodes the attachment payload.
    pub const fn encode(self) -> [u8; 16] {
        self.session_id
    }

    /// Decodes an attachment payload of exactly 16 bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, PayloadError> {
        Ok(Self { session_id: bytes.try_into().map_err(|_| PayloadError::Length)? })
    }
}

/// The session status sent before the first viewport and after lifecycle changes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Status {
    /// This session's lifecycle phase and any final process status.
    pub phase: SessionPhase,
    /// Whether the PTY has no further output. Descendants may outlive the original shell.
    pub output_closed: bool,
}

impl Status {
    /// Encodes a status tag, output closure, and a little-endian process code.
    pub fn encode(self) -> [u8; 6] {
        let (tag, code): (_, i32) = match self.phase {
            SessionPhase::Starting => (0, 0),
            SessionPhase::Live => (1, 0),
            SessionPhase::Recovering => (2, 0),
            SessionPhase::Ended(SessionEnd::ProcessExited { code: None }) => (3, 0),
            SessionPhase::Ended(SessionEnd::ProcessExited { code: Some(code) }) => (4, code),
            SessionPhase::Ended(SessionEnd::HostUnavailable) => (5, 0),
        };
        let [low, byte1, byte2, high] = code.to_le_bytes();
        [tag, u8::from(self.output_closed), low, byte1, byte2, high]
    }

    /// Decodes a status payload. Tags that do not carry a process code must have a zero code.
    pub fn decode(bytes: &[u8]) -> Result<Self, PayloadError> {
        let &[tag, closed, low, byte1, byte2, high] = bytes else { return Err(PayloadError::Length) };
        let code = i32::from_le_bytes([low, byte1, byte2, high]);
        let phase = match (tag, code) {
            (0, 0) => SessionPhase::Starting,
            (1, 0) => SessionPhase::Live,
            (2, 0) => SessionPhase::Recovering,
            (3, 0) => SessionPhase::Ended(SessionEnd::ProcessExited { code: None }),
            (4, code) => SessionPhase::Ended(SessionEnd::ProcessExited { code: Some(code) }),
            (5, 0) => SessionPhase::Ended(SessionEnd::HostUnavailable),
            _ => return Err(PayloadError::Value),
        };
        let output_closed = match closed {
            0 => false,
            1 => true,
            _ => return Err(PayloadError::Value),
        };
        Ok(Self { phase, output_closed })
    }
}

/// The outcome of an input attempt. The frame header echoes the client's input sequence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputAck {
    /// The complete event was accepted into the host input queue.
    Queued,
    /// The caller retains the event for a later retry.
    Full,
    /// The event must be split into smaller pieces before retrying.
    TooLarge { limit: NonZeroU32 },
    /// The terminal input is closed.
    Closed,
}

impl InputAck {
    /// Encodes an outcome tag and its little-endian limit when present.
    pub fn encode(self) -> [u8; 5] {
        let (tag, limit): (_, u32) = match self {
            Self::Queued => (0, 0),
            Self::Full => (1, 0),
            Self::TooLarge { limit } => (2, limit.get()),
            Self::Closed => (3, 0),
        };
        let [low, byte1, byte2, high] = limit.to_le_bytes();
        [tag, low, byte1, byte2, high]
    }

    /// Decodes an acknowledgment payload. Only a too-large response can carry a limit.
    pub fn decode(bytes: &[u8]) -> Result<Self, PayloadError> {
        let &[tag, low, byte1, byte2, high] = bytes else { return Err(PayloadError::Length) };
        let limit = u32::from_le_bytes([low, byte1, byte2, high]);
        match (tag, limit) {
            (0, 0) => Ok(Self::Queued),
            (1, 0) => Ok(Self::Full),
            (2, limit) => NonZeroU32::new(limit).map(|limit| Self::TooLarge { limit }).ok_or(PayloadError::Value),
            (3, 0) => Ok(Self::Closed),
            _ => Err(PayloadError::Value),
        }
    }
}

/// A frame's terminal payload did not match its kind.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PayloadError {
    /// The payload has the wrong byte length.
    Length,
    /// A tag, flag or field has an unsupported value.
    Value,
}

impl fmt::Display for PayloadError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length => output.write_str("invalid terminal payload length"),
            Self::Value => output.write_str("invalid terminal payload field"),
        }
    }
}

impl std::error::Error for PayloadError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_payloads_round_trip_and_reject_invalid_fields() -> Result<(), PayloadError> {
        let attach = Attach { session_id: [23; 16] };
        assert_eq!(Attach::decode(&attach.encode())?, attach);
        assert_eq!(Attach::decode(&[0; 15]), Err(PayloadError::Length));

        let status = Status { phase: SessionPhase::Ended(SessionEnd::ProcessExited { code: Some(-1) }), output_closed: false };
        assert_eq!(Status::decode(&status.encode())?, status);
        assert_eq!(Status::decode(&[1, 0, 1, 0, 0, 0]), Err(PayloadError::Value));
        assert_eq!(Status::decode(&[1, 2, 0, 0, 0, 0]), Err(PayloadError::Value));

        let ack = InputAck::TooLarge { limit: NonZeroU32::new(4096).unwrap() };
        assert_eq!(InputAck::decode(&ack.encode())?, ack);
        assert_eq!(InputAck::decode(&[2, 0, 0, 0, 0]), Err(PayloadError::Value));
        assert!(supports_native_size(MAX_NATIVE_SCREEN));
        assert!(!supports_native_size(ScreenSize { columns: 513, rows: 256 }));
        assert!(!supports_native_size(ScreenSize { columns: 120, rows: 0 }));
        Ok(())
    }
}
