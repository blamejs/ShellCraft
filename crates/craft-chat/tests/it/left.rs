use craft_chat::{Left, Shown};

/// The whole percent shown for `left`, as a basis-point floor: `Percent(p)` is `p * 100`, and
/// "under 1%" and "empty" are 0.
fn shown_floor(left: Left) -> u32 {
    match left.shown() {
        Shown::Percent(p) => u32::from(p) * 100,
        Shown::UnderOnePercent | Shown::Empty => 0,
    }
}

#[test]
fn a_used_percentage_never_shows_more_left_than_reported() {
    // Every used value in tenths and hundredths of a percent, as providers report them.
    for hundredths in 0..=10_000u32 {
        let used = f64::from(hundredths) / 100.0;
        let left = Left::from_used_percent(used).unwrap();
        let exact_left_bp = 10_000 - hundredths;
        // A value in whole hundredths is a whole number of basis points, and keeps it.
        assert_eq!(u32::from(left.basis_points()), exact_left_bp, "{used}% used");
        assert!(shown_floor(left) <= exact_left_bp, "{used}% used shows more left than {exact_left_bp} basis points");
    }
    // Between hundredths, the value rounds toward less left.
    for used in [0.001, 12.345, 37.401, 99.989] {
        let left = Left::from_used_percent(used).unwrap();
        assert!(f64::from(left.basis_points()) < (100.0 - used) * 100.0, "{used}% used gave {} basis points left", left.basis_points());
    }
}

#[test]
fn any_use_takes_the_meter_below_full() {
    let left = Left::from_used_percent(0.0001).unwrap();
    assert!(left < Left::FULL);
    assert_eq!(Left::from_used_percent(0.0), Some(Left::FULL));
}

#[test]
fn the_shown_figure_separates_little_left_from_nothing_left() {
    assert_eq!(Left::from_used_percent(99.5).unwrap().shown(), Shown::UnderOnePercent);
    assert_eq!(Left::from_used_percent(100.0).unwrap().shown(), Shown::Empty);
    assert_eq!(Left::FULL.shown(), Shown::Percent(100));
}

#[test]
fn a_meter_with_anything_left_is_not_empty() {
    // Less than a basis point left still shows as "under 1%", never as nothing left.
    let tiny = [
        Left::from_used_percent(99.995).unwrap(),
        Left::from_used_percent(99.999_999_999_9).unwrap(),
        Left::from_remaining(1, 20_000).unwrap(),
        Left::from_remaining(1, u64::MAX).unwrap(),
    ];
    for left in tiny {
        assert!(!left.is_empty());
        assert_eq!(left.shown(), Shown::UnderOnePercent);
    }
}

#[test]
fn use_above_the_limit_leaves_nothing() {
    for used in [100.0, 100.01, 150.0, 1e300] {
        let left = Left::from_used_percent(used).unwrap();
        assert!(left.is_empty(), "{used}% used left {} basis points", left.basis_points());
    }
}

#[test]
fn unreadable_percentages_are_refused() {
    for used in [-0.01, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(Left::from_used_percent(used), None, "{used} was accepted");
    }
}

#[test]
fn remaining_units_round_down_and_never_exceed_full() {
    // 1 of 3 left is 33.33...%: rounding down keeps it at or under the exact share.
    let third = Left::from_remaining(1, 3).unwrap();
    assert!(u32::from(third.basis_points()) * 3 <= 10_000);
    assert!(Left::from_remaining(2, 3).unwrap() > third);
    assert_eq!(Left::from_remaining(5, 3), Some(Left::FULL));
    assert_eq!(Left::from_remaining(u64::MAX, u64::MAX), Some(Left::FULL));
    assert_eq!(Left::from_remaining(0, 3), Some(Left::EMPTY));
    assert_eq!(Left::from_remaining(0, 0), None);
}

#[test]
fn basis_points_above_full_are_refused_when_built_and_when_read() {
    assert_eq!(Left::from_basis_points(10_001), None);
    assert!(serde_json::from_str::<Left>("10001").is_err());
    let left: Left = serde_json::from_str("2500").unwrap();
    assert_eq!(left.basis_points(), 2_500);
}
