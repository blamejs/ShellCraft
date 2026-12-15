use std::time::Duration;

use craft_chat::{CallError, Fault, Limit, LimitKind, MeterId, ServerTime};

fn at(millis: i64) -> ServerTime {
    ServerTime::from_unix_millis(millis)
}

fn meter(name: &str) -> MeterId {
    MeterId::new(name).unwrap()
}

#[test]
fn only_refusals_before_output_can_be_sent_again() {
    let resendable = [
        CallError::Limited(Limit::brief(Duration::from_secs(1))),
        CallError::Limited(Limit::unattributed(None)),
        CallError::Unauthorized,
        CallError::FileGone { file: "file_1".into() },
        CallError::Transport(Fault::Timeout),
    ];
    for error in resendable {
        assert!(error.refused_before_output(), "{error:?}");
    }
    for error in [CallError::BrokeAfterOutput(Fault::Closed), CallError::Invalid { status: Some(400), message: "bad".into() }] {
        assert!(!error.refused_before_output(), "{error:?}");
    }
}

#[test]
fn a_lasting_limit_names_each_meter_once() {
    let limit = Limit::lasting(vec![meter("seven_day"), meter("five_hour"), meter("seven_day")], None, None);
    assert_eq!(limit.meters(), [meter("five_hour"), meter("seven_day")]);
    assert_eq!(limit.kind(), LimitKind::Lasting);
    assert!(Limit::lasting(Vec::new(), None, None).meters().is_empty());
}

#[test]
fn a_limit_ends_at_a_reset_still_to_come_else_after_the_retry_delay() {
    let now = at(10_000);
    let retry = Some(Duration::from_secs(30));
    assert_eq!(Limit::lasting(Vec::new(), Some(at(90_000)), retry).ends_at(now), Some(at(90_000)));
    // A reset at or before the refusal is ignored in favor of the retry delay.
    assert_eq!(Limit::lasting(Vec::new(), Some(at(9_000)), retry).ends_at(now), Some(at(40_000)));
    assert_eq!(Limit::lasting(Vec::new(), Some(now), retry).ends_at(now), Some(at(40_000)));
    assert_eq!(Limit::lasting(Vec::new(), Some(at(9_000)), None).ends_at(now), None);
    assert_eq!(Limit::brief(Duration::from_secs(2)).ends_at(now), Some(at(12_000)));
}

#[test]
fn a_retry_delay_is_never_cut_short() {
    let now = at(0);
    let end = Limit::brief(Duration::from_micros(1_500)).ends_at(now).unwrap();
    assert!(end.unix_millis() * 1_000 >= 1_500, "ended at {end:?}");
    assert_eq!(Limit::brief(Duration::from_nanos(1)).ends_at(now), Some(at(1)));
}

#[test]
fn an_unattributed_limit_marks_nothing() {
    let limit = Limit::unattributed(Some(Duration::from_secs(5)));
    assert_eq!(limit.ends_at(at(0)), None);
    assert!(limit.meters().is_empty());
    assert_eq!(limit.retry_after(), Some(Duration::from_secs(5)));
}

#[test]
fn an_end_past_the_clock_range_is_none() {
    let late = at(i64::MAX - 10);
    assert_eq!(Limit::brief(Duration::from_secs(1)).ends_at(late), None);
    assert_eq!(Limit::brief(Duration::MAX).ends_at(at(0)), None);
}
