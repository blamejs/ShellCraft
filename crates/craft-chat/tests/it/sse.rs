//! Server-sent events decode as the HTML standard describes, however the bytes are split.

use craft_chat::{SseDecoder, SseError, SseEvent};

fn decode_chunks<'a>(limit: usize, chunks: impl IntoIterator<Item = &'a [u8]>) -> Result<Vec<SseEvent>, SseError> {
    let mut decoder = SseDecoder::new(limit);
    let mut out = Vec::new();
    for chunk in chunks {
        decoder.feed(chunk, &mut out)?;
    }
    Ok(out)
}

fn decode(stream: &[u8]) -> Vec<SseEvent> {
    decode_chunks(1 << 20, [stream]).unwrap()
}

fn data(events: &[SseEvent]) -> Vec<&str> {
    events.iter().map(|e| e.data.as_str()).collect()
}

#[test]
fn every_line_ending_ends_a_line() {
    let events = decode(b"data: a\r\n\r\ndata: b\n\ndata: c\r\rdata: d\r\n\n");
    assert_eq!(data(&events), ["a", "b", "c", "d"]);
}

#[test]
fn splitting_the_bytes_anywhere_gives_the_same_events() {
    let stream = "\u{feff}event: text\r\ndata: caf\u{e9} \u{1f600}\r\n: a comment\r\ndata:second\r\n\r\nevent: stop\rdata: end_turn\r\r".as_bytes();
    let whole = decode(stream);
    assert_eq!(whole.len(), 2);
    for split in 0..=stream.len() {
        let (a, b) = stream.split_at(split);
        assert_eq!(decode_chunks(1 << 20, [a, b]).unwrap(), whole, "split at byte {split}");
    }
    assert_eq!(decode_chunks(1 << 20, stream.chunks(1)).unwrap(), whole, "one byte at a time");
}

#[test]
fn data_lines_join_with_line_feeds_and_keep_their_type() {
    let events = decode(b"event: text\ndata: one\ndata\ndata:  two\n\n");
    assert_eq!(events, [SseEvent { event: "text".into(), data: "one\n\n two".into() }]);
}

#[test]
fn an_event_without_data_is_not_delivered_and_its_type_does_not_carry_over() {
    let events = decode(b"event: ping\n\n: comment only\n\ndata: x\n\n");
    assert_eq!(events, [SseEvent { event: String::new(), data: "x".into() }]);
}

#[test]
fn a_byte_order_mark_is_skipped_only_at_the_start() {
    let events = decode("\u{feff}data: a\n\n\u{feff}data: b\n\n".as_bytes());
    assert_eq!(events.len(), 1, "a byte order mark inside the stream starts a field named with it, which is ignored");
    assert_eq!(events[0].data, "a");
}

#[test]
fn invalid_utf8_is_replaced() {
    let events = decode(b"data: a\xffb\n\n");
    assert_eq!(events[0].data, "a\u{fffd}b");
}

#[test]
fn a_line_or_event_over_the_limit_is_refused() {
    let long_line = format!("data: {}\n\n", "x".repeat(64));
    assert_eq!(decode_chunks(32, [long_line.as_bytes()]), Err(SseError::TooLarge));
    let many_lines = "data: 0123456789\n".repeat(8);
    assert_eq!(decode_chunks(64, [many_lines.as_bytes()]), Err(SseError::TooLarge));
    assert!(decode_chunks(64, [b"data: 0123456789\n\n".as_slice()]).is_ok());
    // 40 bad bytes fit the limit as bytes, but each becomes a 3-byte U+FFFD.
    let mut grows = b"event: ".to_vec();
    grows.extend([0xff; 40]);
    grows.extend(b"\ndata: x\n\n");
    assert_eq!(decode_chunks(64, [grows.as_slice()]), Err(SseError::TooLarge));
}

#[test]
fn the_data_limit_counts_the_delivered_data_only() {
    // Three lines join into 16 bytes of data; the line feed after the last one is not delivered.
    let at_limit = b"data: 12345\ndata: 67890\ndata: abcd\n\n";
    let events = decode_chunks(16, [at_limit.as_slice()]).unwrap();
    assert_eq!(data(&events), ["12345\n67890\nabcd"]);
    let over_limit = b"data: 12345\ndata: 67890\ndata: abcde\n\n";
    assert_eq!(decode_chunks(16, [over_limit.as_slice()]), Err(SseError::TooLarge));
}

#[test]
fn finishing_inside_an_event_reports_the_dropped_bytes() {
    let mut decoder = SseDecoder::new(1 << 10);
    let mut out = Vec::new();
    decoder.feed(b"data: complete\n\ndata: partial\n", &mut out).unwrap();
    assert_eq!(data(&out), ["complete"]);
    assert!(decoder.finish(), "an unfinished event was pending");
    assert!(!decoder.finish(), "nothing is pending after finishing");
}
