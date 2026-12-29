#![no_main]

use std::num::NonZeroU64;

use craft_journal::{Kind, MAX_PAYLOAD, Reader, Timestamp, Writer};
use getrandom::SysRng;
use libfuzzer_sys::fuzz_target;

const STREAM: [u8; 16] = [0x31; 16];

fuzz_target!(|data: &[u8]| {
    // Keep each saved input self-contained so it can replay authenticated frames.
    let Some((key, data)) = data.split_at_checked(32) else { return };
    let key = key.try_into().unwrap();
    let mut reader = Reader::new(data, STREAM, key, NonZeroU64::MIN).unwrap();
    let mut expected = NonZeroU64::MIN.get();
    while let Ok(Some(frame)) = reader.read_next() {
        assert_eq!(frame.sequence.get(), expected);
        assert!(frame.payload.len() <= MAX_PAYLOAD);
        expected += 1;
    }

    if data.len() <= MAX_PAYLOAD {
        // Exercise the authenticated reader with varying payloads and the bounded decoder
        // directly with arbitrary compressed input.
        let mut writer = Writer::new(Vec::new(), STREAM, key, NonZeroU64::MIN).unwrap();
        writer.append(Kind::Output, Timestamp { elapsed_nanos: 0, unix_millis: 0 }, data, &mut SysRng).unwrap();
        let sealed = writer.into_inner();
        let mut reader = Reader::new(sealed.as_slice(), STREAM, key, NonZeroU64::MIN).unwrap();
        assert_eq!(reader.read_next().unwrap().unwrap().payload, data);
        let mut decoded = vec![0; MAX_PAYLOAD];
        let _ = lz4_flex::block::decompress_into(data, &mut decoded);
    }
});
