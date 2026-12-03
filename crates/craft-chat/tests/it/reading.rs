use std::time::Duration;

use craft_chat::{MeterId, MeterStatus, Reading, ReadingError, ReadingSource, Refill, Reported, ResetBasis, ServerTime};

fn meter() -> MeterId {
    MeterId::new("seven_day").unwrap()
}

fn at(millis: i64) -> ServerTime {
    ServerTime::from_unix_millis(millis)
}

#[test]
fn an_unreadable_value_makes_no_reading() {
    let refill = Refill::unknown();
    for reported in [Reported::UsedPercent(f64::NAN), Reported::UsedPercent(-3.0), Reported::Remaining { remaining: 0, limit: 0 }] {
        assert_eq!(Reading::new(meter(), reported, refill, at(0), ReadingSource::CallResponse), Err(ReadingError::Value), "{reported:?}");
    }
}

#[test]
fn a_reset_time_and_its_basis_must_agree() {
    let used = Reported::UsedPercent(10.0);
    let source = ReadingSource::CallResponse;
    let no_time = Refill::Reset { at: None, basis: ResetBasis::Announced };
    let time_without_basis = Refill::Reset { at: Some(at(5)), basis: ResetBasis::Unknown };
    assert_eq!(Reading::new(meter(), used, no_time, at(0), source), Err(ReadingError::ResetBasis));
    assert_eq!(Reading::new(meter(), used, time_without_basis, at(0), source), Err(ReadingError::ResetBasis));
    assert!(Reading::new(meter(), used, Refill::estimated(at(5)), at(0), source).is_ok());
    assert!(Reading::new(meter(), used, Refill::unknown(), at(0), source).is_ok());
}

#[test]
fn a_spent_window_is_spent_until_a_later_reset() {
    let spent = Reported::UsedPercent(100.0);
    let source = ReadingSource::UsageFeed;
    let reading = Reading::new(meter(), spent, Refill::announced(at(60_000)), at(1_000), source).unwrap();
    assert_eq!(reading.spent_until(), Some(at(60_000)));

    // A reset that has already passed, an unknown reset, a meter with something left and a
    // bucket all leave the meter free.
    let past = Reading::new(meter(), spent, Refill::announced(at(500)), at(1_000), source).unwrap();
    assert_eq!(past.spent_until(), None);
    let same_moment = Reading::new(meter(), spent, Refill::announced(at(1_000)), at(1_000), source).unwrap();
    assert_eq!(same_moment.spent_until(), None);
    let unknown = Reading::new(meter(), spent, Refill::unknown(), at(1_000), source).unwrap();
    assert_eq!(unknown.spent_until(), None);
    let some_left = Reading::new(meter(), Reported::UsedPercent(99.99), Refill::announced(at(60_000)), at(1_000), source).unwrap();
    assert_eq!(some_left.spent_until(), None);
    let one_unit_left = Reported::Remaining { remaining: 1, limit: 20_000 };
    let one_unit = Reading::new(meter(), one_unit_left, Refill::announced(at(60_000)), at(1_000), source).unwrap();
    assert_eq!(one_unit.spent_until(), None);
    let bucket = Reading::new(meter(), spent, Refill::Continuous { full_in: Some(Duration::from_secs(40)) }, at(1_000), source).unwrap();
    assert_eq!(bucket.spent_until(), None);
}

#[test]
fn a_stored_reading_reads_back_the_same() {
    let fixed = Reading::new(meter(), Reported::Remaining { remaining: 7, limit: 9 }, Refill::estimated(at(-5)), at(42), ReadingSource::Pushed)
        .unwrap()
        .with_status(MeterStatus::Warning);
    let bucket = Reading::new(
        MeterId::new("requests").unwrap(),
        Reported::UsedPercent(12.5),
        Refill::Continuous { full_in: Some(Duration::from_millis(1_500)) },
        at(7),
        ReadingSource::LimitError,
    )
    .unwrap();
    let no_refill_time =
        Reading::new(meter(), Reported::UsedPercent(1.0), Refill::Continuous { full_in: None }, at(7), ReadingSource::CallResponse).unwrap();
    for reading in [fixed, bucket, no_refill_time] {
        let json = serde_json::to_string(&reading).unwrap();
        assert_eq!(serde_json::from_str::<Reading>(&json).unwrap(), reading, "{json}");
    }
}

#[test]
fn a_stored_copy_of_what_is_left_is_not_trusted() {
    // The stored form says the meter is full, but its reported value says it is spent.
    let json = r#"{"meter":"seven_day","reported":{"used_percent":100.0},"left":10000,
        "refill":{"shape":"fixed","resets_at":60000,"basis":"announced"},"read_at":1000,"source":"usage_feed"}"#;
    let reading: Reading = serde_json::from_str(json).unwrap();
    assert!(reading.left().is_empty());
    assert_eq!(reading.spent_until(), Some(at(60_000)));
}

#[test]
fn a_stored_reading_with_a_broken_rule_is_refused() {
    for json in [
        // A reset time with no basis.
        r#"{"meter":"m","reported":{"used_percent":1.0},"refill":{"shape":"fixed","resets_at":5,"basis":"unknown"},"read_at":0,"source":"pushed"}"#,
        // A limit of 0.
        r#"{"meter":"m","reported":{"remaining":{"remaining":0,"limit":0}},"refill":{"shape":"bucket"},"read_at":0,"source":"pushed"}"#,
        // A meter name with a space.
        r#"{"meter":"a b","reported":{"used_percent":1.0},"refill":{"shape":"bucket"},"read_at":0,"source":"pushed"}"#,
        // A negative percentage.
        r#"{"meter":"m","reported":{"used_percent":-1.0},"refill":{"shape":"bucket"},"read_at":0,"source":"pushed"}"#,
    ] {
        assert!(serde_json::from_str::<Reading>(json).is_err(), "{json}");
    }
}
