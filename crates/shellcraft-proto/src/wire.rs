//! Bounded framing shared by the terminal host and its clients.
//!
//! Authenticate the transport before accepting session operations. The codec does not open
//! sockets or allocate buffers.

use std::fmt;

#[cfg(feature = "local-session")]
pub mod screen;
#[cfg(feature = "local-session")]
pub mod terminal;

/// The version of the native session wire format.
pub const WIRE_VERSION: u16 = 1;
/// Length, version, message kind and sequence, encoded little-endian.
pub const HEADER_BYTES: usize = 16;
/// The most payload bytes a session frame may carry, excluding the header.
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

/// The terminal operation carried by a frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum FrameKind {
    /// Identifies the requested terminal session and attaches a client.
    Attach = 1,
    /// Part of a complete viewport for the frame sequence.
    Keyframe = 2,
    /// Part of an update to the viewport established by a preceding sequence.
    Delta = 3,
    /// Queues terminal input in the session.
    Input = 4,
    /// Closes the session.
    Close = 5,
    /// Reports session state.
    Status = 6,
    /// Requests a complete viewport after a missed or incompatible delta.
    RequestKeyframe = 7,
    /// Acknowledges one input frame, using the input frame's sequence.
    InputAck = 8,
    /// Commits the preceding viewport parts with this sequence. The payload is empty.
    ScreenCommit = 9,
    /// Reports loss of queued input at a canonical-mode line limit. The payload is empty.
    InputOverflow = 10,
}

impl TryFrom<u16> for FrameKind {
    type Error = WireError;

    fn try_from(kind: u16) -> Result<Self, WireError> {
        match kind {
            1 => Ok(Self::Attach),
            2 => Ok(Self::Keyframe),
            3 => Ok(Self::Delta),
            4 => Ok(Self::Input),
            5 => Ok(Self::Close),
            6 => Ok(Self::Status),
            7 => Ok(Self::RequestKeyframe),
            8 => Ok(Self::InputAck),
            9 => Ok(Self::ScreenCommit),
            10 => Ok(Self::InputOverflow),
            _ => Err(WireError::UnknownKind(kind)),
        }
    }
}

/// The fixed-size header, validated before the caller reads or reserves room for the payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameHeader {
    payload_bytes: u32,
    kind: FrameKind,
    sequence: u64,
}

impl FrameHeader {
    /// Creates a header for a payload with the given size.
    pub fn new(kind: FrameKind, sequence: u64, payload_bytes: usize) -> Result<Self, WireError> {
        if payload_bytes > MAX_PAYLOAD_BYTES {
            return Err(WireError::OversizedPayload);
        }
        let payload_bytes = u32::try_from(payload_bytes).map_err(|_| WireError::OversizedPayload)?;
        Ok(Self { payload_bytes, kind, sequence })
    }

    /// Reads a complete header. A version or kind the decoder does not support is an error.
    pub fn decode(bytes: &[u8; HEADER_BYTES]) -> Result<Self, WireError> {
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        if version != WIRE_VERSION {
            return Err(WireError::UnsupportedVersion(version));
        }
        let kind = FrameKind::try_from(u16::from_le_bytes([bytes[6], bytes[7]]))?;
        let payload_bytes = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let payload_bytes = usize::try_from(payload_bytes).map_err(|_| WireError::OversizedPayload)?;
        let sequence = u64::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]]);
        Self::new(kind, sequence, payload_bytes)
    }

    /// Encodes the header, independent of the payload, for a caller-owned write buffer.
    pub fn encode(self) -> [u8; HEADER_BYTES] {
        let mut bytes = [0; HEADER_BYTES];
        bytes[..4].copy_from_slice(&self.payload_bytes.to_le_bytes());
        bytes[4..6].copy_from_slice(&WIRE_VERSION.to_le_bytes());
        bytes[6..8].copy_from_slice(&(self.kind as u16).to_le_bytes());
        bytes[8..].copy_from_slice(&self.sequence.to_le_bytes());
        bytes
    }

    /// The validated payload length, in bytes.
    pub const fn payload_bytes(self) -> usize {
        self.payload_bytes as usize
    }

    /// The operation carried by the frame.
    pub const fn kind(self) -> FrameKind {
        self.kind
    }

    /// The sequence in the sender's stream.
    pub const fn sequence(self) -> u64 {
        self.sequence
    }
}

/// A decoded header and a payload borrowed from caller-owned storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Frame<'a> {
    /// The validated wire header.
    pub header: FrameHeader,
    /// The raw payload for the operation indicated by the header.
    pub payload: &'a [u8],
}

impl<'a> Frame<'a> {
    /// Decodes the first frame and returns the unread suffix. An incomplete frame consumes nothing.
    ///
    /// A complete invalid header is rejected immediately, even if the payload has not arrived.
    pub fn decode_prefix(bytes: &'a [u8]) -> Result<Option<(Self, &'a [u8])>, WireError> {
        let Some((header, body)) = bytes.split_first_chunk::<HEADER_BYTES>() else { return Ok(None) };
        let header = FrameHeader::decode(header)?;
        let Some((payload, rest)) = body.split_at_checked(header.payload_bytes()) else { return Ok(None) };
        Ok(Some((Self { header, payload }, rest)))
    }
}

/// A complete header the session codec cannot accept.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WireError {
    /// The advertised or outgoing payload exceeds the maximum frame payload.
    OversizedPayload,
    /// The header uses a wire version unsupported by this receiver.
    UnsupportedVersion(u16),
    /// No operation has the specified wire code.
    UnknownKind(u16),
}

impl fmt::Display for WireError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OversizedPayload => write!(output, "session payload exceeds {MAX_PAYLOAD_BYTES} bytes"),
            Self::UnsupportedVersion(version) => write!(output, "unsupported session wire version {version}"),
            Self::UnknownKind(kind) => write!(output, "unknown session frame kind {kind}"),
        }
    }
}

impl std::error::Error for WireError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fragmented_prefix_preserves_the_frame_and_any_trailing_bytes() -> Result<(), WireError> {
        let header = FrameHeader::new(FrameKind::Input, 0x0123_4567_89ab_cdef, 3)?;
        assert_eq!(header.encode(), [3, 0, 0, 0, 1, 0, 4, 0, 0xef, 0xcd, 0xab, 0x89, 0x67, 0x45, 0x23, 0x01]);
        let mut bytes = [0; HEADER_BYTES + 4];
        bytes[..HEADER_BYTES].copy_from_slice(&header.encode());
        bytes[HEADER_BYTES..].copy_from_slice(b"abcx");
        for split in 0..HEADER_BYTES + 3 {
            assert!(Frame::decode_prefix(&bytes[..split])?.is_none(), "partial frame at {split}");
        }
        assert_eq!(Frame::decode_prefix(&bytes)?, Some((Frame { header, payload: b"abc" }, b"x".as_slice())));
        assert_eq!(header.kind(), FrameKind::Input);
        assert_eq!(header.sequence(), 0x0123_4567_89ab_cdef);
        Ok(())
    }

    #[test]
    fn invalid_headers_are_rejected_before_the_body_arrives() -> Result<(), WireError> {
        let mut header = FrameHeader::new(FrameKind::Keyframe, 1, MAX_PAYLOAD_BYTES)?.encode();
        assert_eq!(FrameHeader::decode(&header)?.payload_bytes(), MAX_PAYLOAD_BYTES);
        header[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Frame::decode_prefix(&header), Err(WireError::OversizedPayload));
        header[6..8].copy_from_slice(&u16::MAX.to_le_bytes());
        assert_eq!(Frame::decode_prefix(&header), Err(WireError::UnknownKind(u16::MAX)));
        header[4..6].copy_from_slice(&2u16.to_le_bytes());
        assert_eq!(Frame::decode_prefix(&header), Err(WireError::UnsupportedVersion(2)));
        Ok(())
    }
}
