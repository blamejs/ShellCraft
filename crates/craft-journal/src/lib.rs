//! Ordered, authenticated frames over a caller-owned journal stream.
//!
//! The caller owns the file, sync policy, session key, and retention. A writer can run on a
//! background thread. A reader verifies order and authentication before yielding any payload.

#![forbid(unsafe_code)]

#[cfg(feature = "fs")]
mod fs;
#[cfg(feature = "fs")]
pub use fs::{VerifiedPrefix, scan_tail};

use std::io::{self, ErrorKind, Read, Write};
use std::num::NonZeroU64;

use chacha20poly1305::{AeadInOut, KeyInit, Tag, XChaCha20Poly1305, XNonce};
use lz4_flex::block::{CompressTable, compress_into_with_table, decompress_into, get_maximum_output_size};
use rand_core::TryCryptoRng;
use zeroize::Zeroizing;

/// Maximum decoded payload for one journal frame.
pub const MAX_PAYLOAD: usize = 64 * 1024;
const MAX_ENCODED: usize = get_maximum_output_size(MAX_PAYLOAD);
const VERSION: [u8; 4] = *b"SCJ\x01";
const HEADER_BYTES: usize = 64;
const TAG_BYTES: usize = 16;
const PREFIX_BYTES: usize = HEADER_BYTES + TAG_BYTES;

/// The type of event recorded with its original payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Kind {
    Output = 1,
    Resize = 2,
    Mark = 3,
}

/// Both clocks are supplied by the host that captured the event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Timestamp {
    pub elapsed_nanos: u64,
    pub unix_millis: i64,
}

/// A frame valid for the lifetime of the reader's current borrow.
pub struct Frame<'a> {
    pub sequence: NonZeroU64,
    pub timestamp: Timestamp,
    pub kind: Kind,
    pub payload: &'a [u8],
}

struct Cipher {
    stream: [u8; 16],
    cipher: XChaCha20Poly1305,
}

impl Cipher {
    fn new(stream: [u8; 16], key: &[u8; 32]) -> io::Result<Self> {
        let cipher = XChaCha20Poly1305::new_from_slice(key).map_err(io::Error::other)?;
        Ok(Self { stream, cipher })
    }

    fn aad(&self, header: &[u8; HEADER_BYTES]) -> [u8; HEADER_BYTES + 16] {
        let mut aad = [0; HEADER_BYTES + 16];
        aad[..HEADER_BYTES].copy_from_slice(header);
        aad[HEADER_BYTES..].copy_from_slice(&self.stream);
        aad
    }
}

/// Appends complete frames in order. After an I/O error the writer stops, leaving recovery to the
/// file owner. An append returning success reports that the underlying writer accepted every byte.
pub struct Writer<W> {
    inner: W,
    cipher: Cipher,
    compression: CompressTable,
    record: Zeroizing<Vec<u8>>,
    next: NonZeroU64,
    failed: bool,
}

impl<W: Write> Writer<W> {
    pub fn new(inner: W, stream: [u8; 16], key: &[u8; 32], first: NonZeroU64) -> io::Result<Self> {
        Ok(Self {
            inner,
            cipher: Cipher::new(stream, key)?,
            compression: CompressTable::large(),
            record: buffer(PREFIX_BYTES + MAX_ENCODED)?,
            next: first,
            failed: false,
        })
    }

    /// Appends a frame using a nonce from the caller's cryptographic random source.
    pub fn append(&mut self, kind: Kind, timestamp: Timestamp, payload: &[u8], rng: &mut impl TryCryptoRng) -> io::Result<NonZeroU64> {
        self.try_append(kind, timestamp, payload, usize::MAX, rng)?
            .map(|(sequence, _)| sequence)
            .ok_or_else(|| io::Error::other("journal record exceeds the maximum writable size"))
    }

    /// Appends a complete frame if its header, tag and compressed payload fit in `remaining`.
    /// Success returns its sequence and stored byte count. `Ok(None)` leaves the output and
    /// sequence unchanged, so the caller can retry the same event in a new segment.
    pub fn try_append(
        &mut self,
        kind: Kind,
        timestamp: Timestamp,
        payload: &[u8],
        remaining: usize,
        rng: &mut impl TryCryptoRng,
    ) -> io::Result<Option<(NonZeroU64, usize)>> {
        if self.failed {
            return Err(io::Error::other("journal writer stopped after an I/O error"));
        }
        if payload.len() > MAX_PAYLOAD {
            return Err(io::Error::new(ErrorKind::InvalidInput, "journal frame exceeds the payload limit"));
        }
        let next = self.next.checked_add(1).ok_or_else(|| io::Error::other("journal sequence exhausted"))?;
        let sequence = self.next;
        let encoded = compress_into_with_table(payload, &mut self.record[PREFIX_BYTES..], &mut self.compression).map_err(io::Error::other)?;
        let end = PREFIX_BYTES + encoded;
        if end > remaining {
            return Ok(None);
        }
        let mut nonce = [0; 24];
        rng.try_fill_bytes(&mut nonce).map_err(|error| io::Error::other(error.to_string()))?;
        let mut header = [0; HEADER_BYTES];
        header[..4].copy_from_slice(&VERSION);
        header[4] = kind as u8;
        header[8..16].copy_from_slice(&sequence.get().to_le_bytes());
        header[16..24].copy_from_slice(&timestamp.elapsed_nanos.to_le_bytes());
        header[24..32].copy_from_slice(&timestamp.unix_millis.to_le_bytes());
        header[32..36].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        header[36..40].copy_from_slice(&(encoded as u32).to_le_bytes());
        header[40..].copy_from_slice(&nonce);
        let tag = self
            .cipher
            .cipher
            .encrypt_inout_detached(&XNonce::from(nonce), &self.cipher.aad(&header), (&mut self.record[PREFIX_BYTES..end]).into())
            .map_err(|_| io::Error::other("could not seal the journal frame"))?;
        self.record[..HEADER_BYTES].copy_from_slice(&header);
        self.record[HEADER_BYTES..PREFIX_BYTES].copy_from_slice(&tag);

        self.failed = true;
        self.inner.write_all(&self.record[..end])?;
        self.next = next;
        self.failed = false;
        Ok(Some((sequence, end)))
    }

    pub fn into_inner(self) -> W {
        self.inner
    }
}

/// Reads a stream from a known sequence, rejecting truncation, invalid framing and out-of-order
/// frames. The reader owns its working buffers and reuses them for each read.
pub struct Reader<R> {
    inner: R,
    cipher: Cipher,
    stored: Zeroizing<Vec<u8>>,
    plain: Zeroizing<Vec<u8>>,
    next: NonZeroU64,
    confirmed_bytes: u64,
    failed: bool,
}

impl<R: Read> Reader<R> {
    pub fn new(inner: R, stream: [u8; 16], key: &[u8; 32], first: NonZeroU64) -> io::Result<Self> {
        Ok(Self {
            inner,
            cipher: Cipher::new(stream, key)?,
            stored: buffer(MAX_ENCODED)?,
            plain: buffer(MAX_PAYLOAD)?,
            next: first,
            confirmed_bytes: 0,
            failed: false,
        })
    }

    /// The bytes verified since the reader's starting position.
    pub fn confirmed_bytes(&self) -> u64 {
        self.confirmed_bytes
    }

    /// The first sequence the reader has yet to verify. Use it to open the next segment.
    pub fn next_sequence(&self) -> NonZeroU64 {
        self.next
    }

    pub fn read_next(&mut self) -> io::Result<Option<Frame<'_>>> {
        if self.failed {
            return Err(io::Error::other("journal reader stopped after an invalid frame"));
        }
        self.failed = true;
        let metadata = self.read_record()?;
        self.failed = false;
        Ok(metadata.map(|(sequence, timestamp, kind, len)| Frame { sequence, timestamp, kind, payload: &self.plain[..len] }))
    }

    fn read_record(&mut self) -> io::Result<Option<(NonZeroU64, Timestamp, Kind, usize)>> {
        let mut header = [0; HEADER_BYTES];
        loop {
            match self.inner.read(&mut header[..1]) {
                Ok(0) => return Ok(None),
                Ok(_) => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        self.inner.read_exact(&mut header[1..])?;
        if header[..4] != VERSION || header[5..8] != [0; 3] || u64::from_le_bytes(field(&header, 8)?) != self.next.get() {
            return Err(invalid_frame());
        }
        let next = self.next.checked_add(1).ok_or_else(invalid_frame)?;
        let kind = match header[4] {
            1 => Kind::Output,
            2 => Kind::Resize,
            3 => Kind::Mark,
            _ => return Err(invalid_frame()),
        };
        let timestamp = Timestamp { elapsed_nanos: u64::from_le_bytes(field(&header, 16)?), unix_millis: i64::from_le_bytes(field(&header, 24)?) };
        let plain = u32::from_le_bytes(field(&header, 32)?) as usize;
        let stored = u32::from_le_bytes(field(&header, 36)?) as usize;
        if plain > MAX_PAYLOAD || stored > get_maximum_output_size(plain) {
            return Err(invalid_frame());
        }
        let mut tag = [0; TAG_BYTES];
        self.inner.read_exact(&mut tag)?;
        self.inner.read_exact(&mut self.stored[..stored])?;
        let nonce = XNonce::from(field::<24>(&header, 40)?);
        self.cipher
            .cipher
            .decrypt_inout_detached(&nonce, &self.cipher.aad(&header), (&mut self.stored[..stored]).into(), &Tag::from(tag))
            .map_err(|_| invalid_frame())?;
        let size = decompress_into(&self.stored[..stored], &mut self.plain[..plain]).map_err(|_| invalid_frame())?;
        if size != plain {
            return Err(invalid_frame());
        }
        let sequence = self.next;
        self.confirmed_bytes = self.confirmed_bytes.checked_add((PREFIX_BYTES + stored) as u64).ok_or_else(invalid_frame)?;
        self.next = next;
        Ok(Some((sequence, timestamp, kind, plain)))
    }
}

fn buffer(len: usize) -> io::Result<Zeroizing<Vec<u8>>> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(|error| io::Error::new(ErrorKind::OutOfMemory, error))?;
    bytes.resize(len, 0);
    Ok(Zeroizing::new(bytes))
}

fn field<const N: usize>(header: &[u8; HEADER_BYTES], start: usize) -> io::Result<[u8; N]> {
    header.get(start..start + N).and_then(|bytes| bytes.try_into().ok()).ok_or_else(invalid_frame)
}

fn invalid_frame() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "invalid journal frame")
}
