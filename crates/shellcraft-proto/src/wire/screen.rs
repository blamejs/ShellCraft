//! Bounded viewport parts and completion checks for a logical screen update.

use super::terminal::{PayloadError, supports_native_size};
use super::{Frame, FrameKind};
use crate::ScreenFrame;
use crate::session::{ScreenCell, ScreenSize};

/// The little-endian metadata prefix of a viewport part.
pub const PART_HEADER_BYTES: usize = 24;
const CELL_BYTES: usize = 4;
const CONTINUATION: u32 = 1 << 30;
const SINGLE: u32 = 2 << 30;
const WIDE: u32 = 3 << 30;
const CELL_TAG: u32 = WIDE;

/// Metadata preceding the rows in a keyframe or delta part.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PartHeader {
    /// The base screen sequence for a delta. Zero for a keyframe.
    pub base: u64,
    /// The size of the whole viewport.
    pub size: ScreenSize,
    /// The zero-based row and column of the cursor.
    pub cursor: (u16, u16),
    /// The zero-based part index in this logical update.
    pub index: u16,
    /// How many parts make up the update.
    pub parts: u16,
    /// The first zero-based viewport row in this part.
    pub first_row: u16,
    /// The number of consecutive rows carried in this part.
    pub rows: u16,
}

impl PartHeader {
    /// Encodes the metadata before any row data.
    pub fn encode(self) -> [u8; PART_HEADER_BYTES] {
        let mut bytes = [0; PART_HEADER_BYTES];
        bytes[..8].copy_from_slice(&self.base.to_le_bytes());
        let fields = [self.size.columns, self.size.rows, self.cursor.0, self.cursor.1, self.index, self.parts, self.first_row, self.rows];
        for (field, target) in fields.into_iter().zip(bytes[8..].as_chunks_mut::<2>().0) {
            *target = field.to_le_bytes();
        }
        bytes
    }

    fn decode(bytes: &[u8; PART_HEADER_BYTES]) -> Self {
        let read = |index| u16::from_le_bytes([bytes[index], bytes[index + 1]]);
        let base = u64::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7]]);
        Self {
            base,
            size: ScreenSize { columns: read(8), rows: read(10) },
            cursor: (read(12), read(14)),
            index: read(16),
            parts: read(18),
            first_row: read(20),
            rows: read(22),
        }
    }
}

/// A validated part borrowing complete rows from a received frame.
pub struct ScreenPart<'a> {
    header: PartHeader,
    frame: ScreenFrame,
    data: &'a [u8],
}

impl<'a> ScreenPart<'a> {
    /// Validates metadata and every row. Each row has one wrap byte followed by one four-byte
    /// cell per viewport column. An empty delta part can update the cursor alone.
    pub fn decode(frame: Frame<'a>) -> Result<Self, PayloadError> {
        if frame.payload.len() != frame.header.payload_bytes() {
            return Err(PayloadError::Length);
        }
        let Some((header, data)) = frame.payload.split_first_chunk::<PART_HEADER_BYTES>() else { return Err(PayloadError::Length) };
        let header = PartHeader::decode(header);
        let sequence = frame.header.sequence();
        let frame = match frame.header.kind() {
            FrameKind::Keyframe if header.base == 0 && header.rows != 0 => ScreenFrame::Keyframe { sequence },
            FrameKind::Delta if header.base < sequence => ScreenFrame::Delta { sequence, base: header.base },
            _ => return Err(PayloadError::Value),
        };
        if !supports_native_size(header.size)
            || header.cursor.0 >= header.size.rows
            || header.cursor.1 >= header.size.columns
            || header.parts == 0
            || header.parts > header.size.rows
            || header.index >= header.parts
            || header.first_row.checked_add(header.rows).is_none_or(|end| end > header.size.rows)
            || (header.rows == 0 && (header.parts != 1 || header.first_row != 0))
        {
            return Err(PayloadError::Value);
        }
        let row_bytes = row_bytes(header.size);
        if data.len() != usize::from(header.rows) * row_bytes {
            return Err(PayloadError::Length);
        }
        for row in data.chunks_exact(row_bytes) {
            if row[0] > 1 || !valid_cells(row[1..].as_chunks::<CELL_BYTES>().0) {
                return Err(PayloadError::Value);
            }
        }
        Ok(Self { header, frame, data })
    }

    /// The validated metadata for this part.
    pub const fn header(&self) -> PartHeader {
        self.header
    }

    /// Reads one row by index within the part, with its wrap flag and validated cells.
    pub fn row(&self, offset: u16) -> Option<(bool, impl Iterator<Item = ScreenCell> + '_)> {
        let stride = row_bytes(self.header.size);
        let start = usize::from(offset) * stride;
        let row = self.data.get(start..start + stride)?;
        Some((row[0] != 0, row[1..].as_chunks::<CELL_BYTES>().0.iter().filter_map(decode_cell)))
    }
}

/// Encodes a cell as a little-endian word with a two-bit kind and a Unicode scalar when present.
pub fn encode_cell(cell: ScreenCell) -> [u8; CELL_BYTES] {
    let value = match cell {
        ScreenCell::Blank => 0,
        ScreenCell::Continuation => CONTINUATION,
        ScreenCell::Single(value) => SINGLE | u32::from(value),
        ScreenCell::Wide(value) => WIDE | u32::from(value),
    };
    value.to_le_bytes()
}

fn decode_cell(bytes: &[u8; CELL_BYTES]) -> Option<ScreenCell> {
    let word = u32::from_le_bytes(*bytes);
    match word {
        0 => Some(ScreenCell::Blank),
        CONTINUATION => Some(ScreenCell::Continuation),
        _ if word & CELL_TAG == SINGLE => char::from_u32(word & !CELL_TAG).map(ScreenCell::Single),
        _ if word & CELL_TAG == WIDE => char::from_u32(word & !CELL_TAG).map(ScreenCell::Wide),
        _ => None,
    }
}

fn valid_cells(cells: &[[u8; CELL_BYTES]]) -> bool {
    // Both scalar tags set the SINGLE bit.
    let mut expects_continuation = false;
    for word in cells.iter().copied().map(u32::from_le_bytes) {
        if expects_continuation {
            if word != CONTINUATION {
                return false;
            }
        } else if word != 0 && (word & SINGLE == 0 || char::from_u32(word & !CELL_TAG).is_none()) {
            return false;
        }
        expects_continuation = word & CELL_TAG == WIDE;
    }
    !expects_continuation
}

fn row_bytes(size: ScreenSize) -> usize {
    1 + usize::from(size.columns) * CELL_BYTES
}

/// Checks one logical screen update at a time. The adapter stages cells in its own bounded
/// buffer and applies them to the live screen only when this tracker accepts the commit.
#[derive(Debug, Default)]
pub struct ScreenAssembly {
    pending: Option<Pending>,
}

/// The state to apply after a valid commit. Check the logical frame with the screen sequence
/// tracker before applying its staged rows, size or cursor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScreenUpdate {
    /// A full viewport or change relative to an applied sequence.
    pub frame: ScreenFrame,
    /// The viewport dimensions used by the staged rows.
    pub size: ScreenSize,
    /// The zero-based row and column after applying the update.
    pub cursor: (u16, u16),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Identity {
    frame: ScreenFrame,
    size: ScreenSize,
    cursor: (u16, u16),
    parts: u16,
}

#[derive(Debug)]
struct Pending {
    identity: Identity,
    next_part: u16,
    next_row: u16,
}

impl ScreenAssembly {
    /// Records the next part. Parts must agree on metadata and carry ordered, disjoint rows.
    /// A keyframe must cover every viewport row.
    pub fn accept(&mut self, part: &ScreenPart<'_>) -> Result<(), PayloadError> {
        let PartHeader { size, cursor, index, parts, first_row, rows, .. } = part.header;
        let identity = Identity { frame: part.frame, size, cursor, parts };
        let pending = self.pending.get_or_insert(Pending { identity, next_part: 0, next_row: 0 });
        let keyframe = matches!(part.frame, ScreenFrame::Keyframe { .. });
        if identity != pending.identity || index != pending.next_part || first_row < pending.next_row || (keyframe && first_row != pending.next_row) {
            self.reset();
            return Err(PayloadError::Value);
        }
        pending.next_part += 1;
        pending.next_row = first_row + rows;
        Ok(())
    }

    /// Verifies the bodyless commit. A delta must match the size of the already applied viewport.
    pub fn commit(&mut self, frame: Frame<'_>, applied_size: Option<ScreenSize>) -> Result<ScreenUpdate, PayloadError> {
        let pending = self.pending.take().ok_or(PayloadError::Value)?;
        let keyframe = matches!(pending.identity.frame, ScreenFrame::Keyframe { .. });
        let sequence = match pending.identity.frame {
            ScreenFrame::Keyframe { sequence } | ScreenFrame::Delta { sequence, .. } => sequence,
        };
        if frame.header.kind() != FrameKind::ScreenCommit
            || !frame.payload.is_empty()
            || frame.header.payload_bytes() != 0
            || frame.header.sequence() != sequence
            || pending.next_part != pending.identity.parts
            || (keyframe && pending.next_row != pending.identity.size.rows)
            || (!keyframe && applied_size != Some(pending.identity.size))
        {
            return Err(PayloadError::Value);
        }
        Ok(ScreenUpdate { frame: pending.identity.frame, size: pending.identity.size, cursor: pending.identity.cursor })
    }

    /// Discards the current part sequence after a disconnect or invalid frame.
    pub fn reset(&mut self) {
        self.pending = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::FrameHeader;

    fn make_part(header: PartHeader, first: ScreenCell, second: ScreenCell) -> [u8; PART_HEADER_BYTES + 9] {
        let mut body = [0; PART_HEADER_BYTES + 9];
        body[..PART_HEADER_BYTES].copy_from_slice(&header.encode());
        body[PART_HEADER_BYTES] = 1;
        body[PART_HEADER_BYTES + 1..PART_HEADER_BYTES + 5].copy_from_slice(&encode_cell(first));
        body[PART_HEADER_BYTES + 5..].copy_from_slice(&encode_cell(second));
        body
    }

    #[test]
    fn a_keyframe_requires_every_part_and_viewport_row() -> Result<(), Box<dyn std::error::Error>> {
        let metadata = PartHeader { base: 0, size: ScreenSize { columns: 2, rows: 2 }, cursor: (0, 1), index: 0, parts: 2, first_row: 0, rows: 1 };
        let head = make_part(metadata, ScreenCell::Wide('界'), ScreenCell::Continuation);
        let tail = make_part(PartHeader { index: 1, first_row: 1, ..metadata }, ScreenCell::Single('a'), ScreenCell::Blank);
        let header = FrameHeader::new(FrameKind::Keyframe, 10, head.len())?;
        let commit = Frame { header: FrameHeader::new(FrameKind::ScreenCommit, 10, 0)?, payload: &[] };
        let head = ScreenPart::decode(Frame { header, payload: &head })?;
        let tail = ScreenPart::decode(Frame { header, payload: &tail })?;
        let (wrapped, cells) = head.row(0).ok_or(PayloadError::Value)?;
        assert!(wrapped && cells.eq([ScreenCell::Wide('界'), ScreenCell::Continuation]));
        assert!(head.row(1).is_none());

        let mut assembly = ScreenAssembly::default();
        assembly.accept(&head)?;
        assert_eq!(assembly.commit(commit, None), Err(PayloadError::Value));
        assert_eq!(assembly.accept(&tail), Err(PayloadError::Value));
        assembly.accept(&head)?;
        assembly.accept(&tail)?;
        assert_eq!(
            assembly.commit(commit, None),
            Ok(ScreenUpdate { frame: ScreenFrame::Keyframe { sequence: 10 }, size: metadata.size, cursor: metadata.cursor })
        );
        Ok(())
    }

    #[test]
    fn an_invalid_cell_or_row_flags_prevent_staging() -> Result<(), Box<dyn std::error::Error>> {
        let metadata = PartHeader { base: 0, size: ScreenSize { columns: 2, rows: 1 }, cursor: (0, 0), index: 0, parts: 1, first_row: 0, rows: 1 };
        let mut body = make_part(metadata, ScreenCell::Blank, ScreenCell::Blank);
        let header = FrameHeader::new(FrameKind::Delta, 1, body.len())?;
        body[PART_HEADER_BYTES] = 2;
        assert!(matches!(ScreenPart::decode(Frame { header, payload: &body }), Err(PayloadError::Value)));
        body[PART_HEADER_BYTES] = 0;
        body[PART_HEADER_BYTES + 1..PART_HEADER_BYTES + 5].copy_from_slice(&(SINGLE | 0xd800).to_le_bytes());
        assert!(matches!(ScreenPart::decode(Frame { header, payload: &body }), Err(PayloadError::Value)));
        let unpaired = make_part(metadata, ScreenCell::Continuation, ScreenCell::Wide('界'));
        assert!(matches!(ScreenPart::decode(Frame { header, payload: &unpaired }), Err(PayloadError::Value)));
        Ok(())
    }

    #[test]
    fn a_delta_cannot_expand_the_already_applied_viewport() -> Result<(), Box<dyn std::error::Error>> {
        let size = ScreenSize { columns: 2, rows: 1 };
        let metadata = PartHeader { base: 0, size, cursor: (0, 1), index: 0, parts: 1, first_row: 0, rows: 0 }.encode();
        let update = ScreenPart::decode(Frame { header: FrameHeader::new(FrameKind::Delta, 1, metadata.len())?, payload: &metadata })?;
        let commit = Frame { header: FrameHeader::new(FrameKind::ScreenCommit, 1, 0)?, payload: &[] };
        let mut assembly = ScreenAssembly::default();
        assembly.accept(&update)?;
        assert_eq!(assembly.commit(commit, Some(ScreenSize { columns: 1, rows: 1 })), Err(PayloadError::Value));
        assembly.accept(&update)?;
        assert_eq!(assembly.commit(commit, Some(size))?.cursor, (0, 1));
        Ok(())
    }
}
