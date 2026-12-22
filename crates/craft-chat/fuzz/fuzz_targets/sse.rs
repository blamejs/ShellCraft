#![no_main]

use craft_chat::{SseDecoder, SseError, SseEvent};
use libfuzzer_sys::fuzz_target;

const LIMIT: usize = 4096;

/// The events of `data` fed `size` bytes at a time, and the error that ended them, if any.
fn decode(data: &[u8], size: usize) -> (Vec<SseEvent>, Option<SseError>) {
    let mut decoder = SseDecoder::new(LIMIT);
    let mut out = Vec::new();
    for chunk in data.chunks(size) {
        if let Err(error) = decoder.feed(chunk, &mut out) {
            return (out, Some(error));
        }
    }
    decoder.finish();
    (out, None)
}

// Any bytes decode to the same events, and the same error, however they are split, and no event is
// larger than the limit. The first byte picks the split size.
fuzz_target!(|data: &[u8]| {
    let Some((&size, stream)) = data.split_first() else { return };
    let whole = decode(stream, stream.len().max(1));
    assert_eq!(decode(stream, usize::from(size).max(1)), whole);
    assert!(whole.0.iter().all(|e| e.data.len() <= LIMIT && e.event.len() <= LIMIT));
});
