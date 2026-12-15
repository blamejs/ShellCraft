use craft_chat::meter::MAX_METER_ID_LEN;
use craft_chat::{MeterId, MeterIdError};

#[test]
fn provider_meter_names_are_accepted() {
    for name in ["five_hour", "seven_day", "seven_day:model-class.large", "RPM"] {
        assert_eq!(MeterId::new(name).unwrap().as_str(), name);
    }
}

#[test]
fn empty_long_and_unexpected_names_are_refused() {
    assert_eq!(MeterId::new(""), Err(MeterIdError::Empty));
    assert!(MeterId::new("a".repeat(MAX_METER_ID_LEN)).is_ok());
    assert_eq!(MeterId::new("a".repeat(MAX_METER_ID_LEN + 1)), Err(MeterIdError::TooLong { len: MAX_METER_ID_LEN + 1 }));
    for (name, at, ch) in [("five hour", 4, ' '), ("week/1", 4, '/'), ("a\nb", 1, '\n'), ("päß", 1, 'ä'), ("\u{202e}x", 0, '\u{202e}')] {
        assert_eq!(MeterId::new(name), Err(MeterIdError::Character { at, ch }), "{name:?}");
    }
}

#[test]
fn names_are_checked_when_read() {
    assert!(serde_json::from_str::<MeterId>("\"\"").is_err());
    assert!(serde_json::from_str::<MeterId>("\"five hour\"").is_err());
    let id: MeterId = serde_json::from_str("\"five_hour\"").unwrap();
    assert_eq!(serde_json::to_string(&id).unwrap(), "\"five_hour\"");
}
