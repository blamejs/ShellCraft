#![no_main]

use craft_chat::{Left, MeterId, Reading, Refill, ResetBasis, TokenUsage};
use libfuzzer_sys::fuzz_target;

// Every stored form the crate reads. A reading that is accepted keeps its rules and reads back the
// same after it is written again.
fuzz_target!(|data: &[u8]| {
    let _ = serde_json::from_slice::<MeterId>(data);
    let _ = serde_json::from_slice::<Left>(data);
    let _ = serde_json::from_slice::<TokenUsage>(data);
    let Ok(reading) = serde_json::from_slice::<Reading>(data) else { return };
    assert_eq!(Some(reading.left()), reading.reported().left());
    if let Refill::Reset { at, basis } = reading.refill() {
        assert_eq!(at.is_none(), basis == ResetBasis::Unknown);
    }
    if let Ok(again) = serde_json::to_vec(&reading) {
        assert_eq!(serde_json::from_slice::<Reading>(&again).ok(), Some(reading));
    }
});
