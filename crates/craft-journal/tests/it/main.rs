#![cfg(not(target_arch = "wasm32"))]

use std::io::{self, ErrorKind, Write};
use std::mem::MaybeUninit;
use std::num::NonZeroU64;

use craft_journal::{Kind, MAX_PAYLOAD, Reader, Timestamp, Writer};
use craft_testkit::hostile::{HammerConfig, hammer};
use getrandom::SysRng;

const STREAM: [u8; 16] = [0x31; 16];
fn fixture_key() -> io::Result<[u8; 32]> {
    let mut bytes = [MaybeUninit::uninit(); 32];
    let key = getrandom::fill_uninit(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    key.try_into().map_err(io::Error::other)
}
const INITIAL: NonZeroU64 = NonZeroU64::MIN;
const METADATA: Timestamp = Timestamp { elapsed_nanos: 8, unix_millis: 42 };

#[test]
fn reads_records_in_increasing_order_with_both_clocks_and_original_bytes() -> io::Result<()> {
    let key = fixture_key()?;
    let mut writer = Writer::new(Vec::new(), STREAM, &key, INITIAL)?;
    let payload: Vec<u8> = (0..MAX_PAYLOAD).map(|index| (index % 251) as u8).collect();
    let a = writer.append(Kind::Output, METADATA, &payload, &mut SysRng)?;
    let b = writer.append(Kind::Resize, METADATA, b"40x20", &mut SysRng)?;
    let c = writer.append(Kind::Mark, METADATA, b"", &mut SysRng)?;
    assert!(a < b && b < c);

    let sealed = writer.into_inner();
    let mut reader = Reader::new(sealed.as_slice(), STREAM, &key, INITIAL)?;
    for (sequence, kind, bytes) in [(a, Kind::Output, payload.as_slice()), (b, Kind::Resize, b"40x20"), (c, Kind::Mark, b"")] {
        let frame = reader.read_next()?.ok_or(ErrorKind::UnexpectedEof)?;
        assert_eq!(frame.sequence, sequence);
        assert_eq!(frame.timestamp, METADATA);
        assert_eq!(frame.kind, kind);
        assert_eq!(frame.payload, bytes);
    }
    assert!(reader.read_next()?.is_none());
    Ok(())
}

#[test]
fn reads_the_frozen_version_one_fixture() -> io::Result<()> {
    // The first 32 bytes are a public test key. The remaining bytes are synthetic records
    // generated for this test with the journal v1 writer in commit f3825ff2.
    let fixture = include_str!("../fixtures/journal/v1/records.hex");
    let bytes = fixture
        .split_ascii_whitespace()
        .flat_map(|line| (0..line.len()).step_by(2).map(move |index| u8::from_str_radix(&line[index..index + 2], 16)))
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    let (key, records) = bytes.split_at_checked(32).ok_or(ErrorKind::InvalidData)?;
    let first = NonZeroU64::new(7).ok_or(ErrorKind::InvalidInput)?;
    let key = key.try_into().map_err(io::Error::other)?;
    let mut reader = Reader::new(records, STREAM, key, first)?;
    for (sequence, timestamp, kind, payload) in [
        (7, Timestamp { elapsed_nanos: 70, unix_millis: -5 }, Kind::Output, b"v1 fixture\r\n\x1b[32mgreen\x1b[0m\r\n".as_slice()),
        (8, Timestamp { elapsed_nanos: 80, unix_millis: 5 }, Kind::Resize, &[80, 0, 24, 0, 0x20, 3, 0xe0, 1]),
        (9, Timestamp { elapsed_nanos: 90, unix_millis: 6 }, Kind::Mark, b""),
    ] {
        let frame = reader.read_next()?.ok_or(ErrorKind::UnexpectedEof)?;
        assert_eq!(frame.sequence.get(), sequence);
        assert_eq!(frame.timestamp, timestamp);
        assert_eq!(frame.kind, kind);
        assert_eq!(frame.payload, payload);
    }
    assert!(reader.read_next()?.is_none());

    #[cfg(feature = "fs")]
    {
        use std::io::Seek;

        let mut file = tempfile::tempfile()?;
        file.write_all(records)?;
        let prefix = craft_journal::scan_tail(&mut file, STREAM, key, first)?;
        assert_eq!(prefix.bytes, records.len() as u64);
        assert_eq!(prefix.next_sequence.get(), 10);
        assert!(!prefix.unverified_tail);
        assert_eq!(file.stream_position()?, prefix.bytes);
    }
    Ok(())
}
#[cfg(feature = "fs")]
#[test]
fn file_recovery_batches_reads_over_multiple_buffer_fills() -> io::Result<()> {
    use std::io::{Cursor, Read, Seek, SeekFrom};

    struct ReadTally<'a> {
        bytes: Cursor<&'a [u8]>,
        reads: usize,
    }

    impl Read for ReadTally<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            self.bytes.read(buffer)
        }
    }

    impl Seek for ReadTally<'_> {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.bytes.seek(position)
        }
    }

    let key = fixture_key()?;
    let mut writer = Writer::new(Vec::new(), STREAM, &key, INITIAL)?;
    for _ in 0..1024 {
        writer.append(Kind::Output, METADATA, b"test record", &mut SysRng)?;
    }
    let records = writer.into_inner();
    let max_reads = records.len().div_ceil(32 * 1024) + 1;
    let mut source = ReadTally { bytes: Cursor::new(&records), reads: 0 };
    let prefix = craft_journal::scan_tail(&mut source, STREAM, &key, INITIAL)?;

    assert_eq!(prefix.bytes, records.len() as u64);
    assert_eq!(prefix.next_sequence.get(), 1025);
    assert!(!prefix.unverified_tail);
    assert!(source.reads <= max_reads, "expected at most {max_reads} reads, found {}", source.reads);
    Ok(())
}

#[test]
fn a_truncated_record_fails_after_the_last_complete_frame() -> io::Result<()> {
    let key = fixture_key()?;
    let mut writer = Writer::new(Vec::new(), STREAM, &key, INITIAL)?;
    let previous = writer.append(Kind::Output, METADATA, b"first complete record", &mut SysRng)?;
    writer.append(Kind::Output, METADATA, b"incomplete record", &mut SysRng)?;
    let mut sealed = writer.into_inner();
    sealed.pop();
    let mut reader = Reader::new(sealed.as_slice(), STREAM, &key, INITIAL)?;
    assert_eq!(reader.read_next()?.map(|frame| frame.sequence), Some(previous));
    let failure = reader.read_next().err().ok_or(ErrorKind::InvalidData)?;
    assert_eq!(failure.kind(), ErrorKind::UnexpectedEof);
    assert!(reader.read_next().is_err());
    Ok(())
}

#[test]
fn a_read_failure_at_the_start_of_a_frame_is_not_a_clean_end() -> io::Result<()> {
    let key = fixture_key()?;
    struct ShortSource(bool);

    impl io::Read for ShortSource {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            if std::mem::replace(&mut self.0, false) {
                return Err(ErrorKind::Interrupted.into());
            }
            Err(ErrorKind::UnexpectedEof.into())
        }
    }

    let mut reader = Reader::new(ShortSource(true), STREAM, &key, INITIAL)?;
    assert!(matches!(reader.read_next(), Err(error) if error.kind() == ErrorKind::UnexpectedEof));
    Ok(())
}

#[test]
fn authenticated_records_are_rejected_with_a_different_stream_identity() -> io::Result<()> {
    let key = fixture_key()?;
    let mut writer = Writer::new(Vec::new(), STREAM, &key, INITIAL)?;
    writer.append(Kind::Output, METADATA, b"record", &mut SysRng)?;
    let sealed = writer.into_inner();
    let mut reader = Reader::new(sealed.as_slice(), [0x32; 16], &key, INITIAL)?;
    let failure = reader.read_next().err().ok_or(ErrorKind::UnexpectedEof)?;
    assert_eq!(failure.kind(), ErrorKind::InvalidData);
    Ok(())
}

#[test]
fn partial_write_stops_the_writer_before_a_retry_can_append_past_it() -> io::Result<()> {
    let key = fixture_key()?;
    struct FailingWriter {
        captured: Vec<u8>,
        remaining: usize,
    }

    impl Write for FailingWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let len = self.remaining.min(bytes.len());
            if len == 0 {
                return Err(ErrorKind::BrokenPipe.into());
            }
            self.captured.extend_from_slice(&bytes[..len]);
            self.remaining -= len;
            Ok(len)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut writer = Writer::new(FailingWriter { captured: Vec::new(), remaining: 25 }, STREAM, &key, INITIAL)?;
    let failure = writer.append(Kind::Output, METADATA, b"first record", &mut SysRng).unwrap_err();
    assert_eq!(failure.kind(), ErrorKind::BrokenPipe);
    let retry = writer.append(Kind::Output, METADATA, b"second record", &mut SysRng).unwrap_err();
    assert_eq!(retry.kind(), ErrorKind::Other);
    let captured = writer.into_inner().captured;
    assert!(!captured.is_empty());
    Ok(())
}

#[cfg(feature = "fs")]
#[test]
fn an_appended_segment_can_be_synced_and_opened_for_replay() -> io::Result<()> {
    let key = fixture_key()?;
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("segment");
    let file = std::fs::File::create_new(&path)?;
    let mut writer = Writer::new(file, STREAM, &key, INITIAL)?;
    let sequence = writer.append(Kind::Output, METADATA, b"complete line", &mut SysRng)?;
    writer.sync()?;
    drop(writer);

    let file = std::fs::File::open(path)?;
    let mut reader = Reader::new(std::io::BufReader::new(file), STREAM, &key, INITIAL)?;
    let frame = reader.read_next()?.ok_or(ErrorKind::UnexpectedEof)?;
    assert_eq!(frame.sequence, sequence);
    assert_eq!(frame.payload, b"complete line");
    assert!(reader.read_next()?.is_none());
    Ok(())
}

#[cfg(feature = "fs")]
#[test]
fn a_frame_fits_exactly_or_can_be_retried_in_the_next_segment() -> io::Result<()> {
    let key = fixture_key()?;
    let previous = tempfile::NamedTempFile::new()?;
    let mut segment = Writer::new(previous.reopen()?, STREAM, &key, INITIAL)?;
    let payload = vec![b'x'; MAX_PAYLOAD];
    let (first, stored) = segment.try_append(Kind::Output, METADATA, &payload, usize::MAX, &mut SysRng)?.ok_or(ErrorKind::InvalidData)?;
    assert!(stored < payload.len());
    assert_eq!(segment.try_append(Kind::Output, METADATA, &payload, stored - 1, &mut SysRng)?, None);

    let directory = tempfile::tempdir()?;
    let occupied = directory.path().join("occupied");
    std::fs::write(&occupied, b"existing bytes")?;
    assert_eq!(segment.rotate(&occupied).unwrap_err().kind(), ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(occupied)?, b"existing bytes");
    let next_path = directory.path().join("next");
    segment.rotate(&next_path)?;
    let mut file = previous.reopen()?;
    let prefix = craft_journal::scan_tail(&mut file, STREAM, &key, INITIAL)?;
    assert_eq!(prefix.bytes, stored as u64);
    assert!(!prefix.unverified_tail);
    assert_eq!(prefix.next_sequence.get(), first.get() + 1);

    assert_eq!(segment.try_append(Kind::Output, METADATA, &payload, stored, &mut SysRng)?, Some((prefix.next_sequence, stored)));
    segment.sync()?;
    drop(segment);
    let mut file = std::fs::File::open(next_path)?;
    let second = craft_journal::scan_tail(&mut file, STREAM, &key, prefix.next_sequence)?;
    assert_eq!(second.bytes, stored as u64);
    std::io::Seek::rewind(&mut file)?;
    let mut reader = Reader::new(file, STREAM, &key, prefix.next_sequence)?;
    assert_eq!(reader.read_next()?.map(|frame| frame.payload), Some(payload.as_slice()));
    assert!(reader.read_next()?.is_none());
    Ok(())
}

#[cfg(feature = "fs")]
#[test]
fn an_unverified_tail_stays_intact_and_replay_can_continue_in_a_new_segment() -> io::Result<()> {
    let key = fixture_key()?;
    use std::io::{Read, Seek};

    let mut writer = Writer::new(tempfile::tempfile()?, STREAM, &key, INITIAL)?;
    let first = writer.append(Kind::Output, METADATA, b"first", &mut SysRng)?;
    let next = writer.append(Kind::Output, METADATA, b"partial", &mut SysRng)?;
    let mut segment = writer.into_inner();
    let before = segment.stream_position()?;
    segment.set_len(before - 1)?;

    let prefix = craft_journal::scan_tail(&mut segment, STREAM, &key, INITIAL)?;
    assert!(prefix.unverified_tail);
    assert!(prefix.bytes < before - 1);
    assert_eq!(segment.metadata()?.len(), before - 1);
    assert_eq!(prefix.next_sequence, next);
    segment.rewind()?;
    let mut reader = Reader::new(segment.take(prefix.bytes), STREAM, &key, INITIAL)?;
    assert_eq!(reader.read_next()?.map(|frame| (frame.sequence, frame.payload)), Some((first, b"first".as_slice())));
    assert!(reader.read_next()?.is_none());

    let mut writer = Writer::new(tempfile::tempfile()?, STREAM, &key, prefix.next_sequence)?;
    assert_eq!(writer.append(Kind::Mark, METADATA, b"recovered", &mut SysRng)?, next);
    let mut segment = writer.into_inner();
    segment.rewind()?;
    let mut reader = Reader::new(segment, STREAM, &key, prefix.next_sequence)?;
    assert_eq!(reader.read_next()?.map(|frame| (frame.sequence, frame.payload)), Some((next, b"recovered".as_slice())));
    assert!(reader.read_next()?.is_none());
    Ok(())
}

#[cfg(feature = "fs")]
#[test]
fn recovery_keeps_complete_records_when_stream_verification_fails() -> io::Result<()> {
    let key = fixture_key()?;
    let mut writer = Writer::new(tempfile::tempfile()?, STREAM, &key, INITIAL)?;
    writer.append(Kind::Output, METADATA, b"complete", &mut SysRng)?;
    let mut file = writer.into_inner();
    let bytes = file.metadata()?.len();
    let error = craft_journal::scan_tail(&mut file, [0x32; 16], &key, INITIAL).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert_eq!(file.metadata()?.len(), bytes);
    Ok(())
}

#[test]
fn journal_framing_survives_damaged_records() -> io::Result<()> {
    let key = fixture_key()?;
    let mut writer = Writer::new(Vec::new(), STREAM, &key, INITIAL)?;
    writer.append(Kind::Output, METADATA, b"line of terminal output", &mut SysRng)?;
    writer.append(Kind::Mark, METADATA, b"mark", &mut SysRng)?;
    hammer(&HammerConfig::new("journal record framing", 512), &writer.into_inner(), move |data| {
        let mut reader = Reader::new(data, STREAM, &key, INITIAL).unwrap();
        let mut expected = INITIAL.get();
        while let Ok(Some(frame)) = reader.read_next() {
            assert_eq!(frame.sequence.get(), expected);
            assert!(frame.payload.len() <= MAX_PAYLOAD);
            expected += 1;
        }
    });
    Ok(())
}
