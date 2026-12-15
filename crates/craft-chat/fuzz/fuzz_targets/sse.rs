#![no_main]

use craft_chat::{SseDecoder, SseError, SseEvent};
use libfuzzer_sys::fuzz_target;

const LIMIT: usize = 4096;

fn decode(data: &[u8], size: usize) -> Result<Vec<SseEvent>, SseError> {
    let mut decoder = SseDecoder::new(LIMIT);
    let mut out = Vec::new();
    for chunk in data.chunks(size) {
        decoder.feed(chunk, &mut out)?;
    }
    decoder.finish();
    Ok(out)
}

// Any bytes decode to the same events, or the same error, however they are split, and no event is
// larger than the limit. The first byte picks the split size.
fuzz_target!(|data: &[u8]| {
    let Some((&size, stream)) = data.split_first() else { return };
    let whole = decode(stream, stream.len().max(1));
    assert_eq!(decode(stream, usize::from(size).max(1)), whole);
    if let Ok(events) = whole {
        assert!(events.iter().all(|e| e.data.len() <= LIMIT && e.event.len() <= LIMIT));
    }
});
