//! Damaged stored readings fail cleanly, and any reading that is accepted keeps its rules.

use craft_chat::{Reading, Refill, ResetBasis};
use craft_testkit::hostile::{HammerConfig, hammer};

const SEEDS: [&str; 3] = [
    r#"{"meter":"seven_day","reported":{"used_percent":37.4},"left":6260,"refill":{"shape":"fixed","resets_at":1767225600000,"basis":"announced"},"status":"warning","read_at":1767200000000,"source":"usage_feed"}"#,
    r#"{"meter":"requests","reported":{"remaining":{"remaining":17,"limit":50}},"refill":{"shape":"bucket","full_in_ms":40000},"read_at":-1,"source":"call_response"}"#,
    r#"{"meter":"five_hour","reported":{"used_percent":100},"refill":{"shape":"fixed","basis":"unknown"},"read_at":0,"source":"limit_error"}"#,
];

fn check(data: &[u8]) {
    let Ok(reading) = serde_json::from_slice::<Reading>(data) else { return };
    assert_eq!(Some(reading.left()), reading.reported().left(), "what is left does not follow the reported value");
    if let Refill::Reset { at, basis } = reading.refill() {
        assert_eq!(at.is_none(), basis == ResetBasis::Unknown, "a reset time and its basis disagree");
    }
    if let Some(until) = reading.spent_until() {
        assert!(reading.left().is_empty() && until > reading.read_at());
    }
    let again = serde_json::to_vec(&reading).unwrap();
    assert_eq!(serde_json::from_slice::<Reading>(&again).unwrap(), reading, "a reading does not read back the same");
}

#[test]
fn damaged_stored_readings_fail_cleanly() {
    for (i, seed) in SEEDS.iter().enumerate() {
        assert!(serde_json::from_str::<Reading>(seed).is_ok(), "seed {i} does not read");
        hammer(&HammerConfig::new(&format!("craft-chat reading seed {i}"), 4_000), seed.as_bytes(), check);
    }
}
