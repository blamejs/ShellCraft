use shellcraft_proto::{FrameDisposition, ScreenFrame, ScreenSequence};

#[test]
fn a_delta_waits_for_a_keyframe_then_uses_the_applied_base() {
    let mut receiver = ScreenSequence::new();
    let first = ScreenFrame::Keyframe { sequence: 20 };
    let coalesced = ScreenFrame::Delta { sequence: 24, base: 20 };
    assert_eq!(receiver.inspect(coalesced), FrameDisposition::RequestKeyframe);
    assert_eq!(receiver.inspect(first), FrameDisposition::Apply);
    assert_eq!(receiver.applied(), None, "inspecting a keyframe does not apply its screen");
    assert_eq!(receiver.commit(first), FrameDisposition::Apply);
    assert_eq!(receiver.commit(coalesced), FrameDisposition::Apply);
    assert_eq!(receiver.applied(), Some(24));
}

#[test]
fn stale_frames_and_missing_bases_leave_the_current_screen_unchanged() {
    let mut receiver = ScreenSequence::new();
    assert_eq!(receiver.commit(ScreenFrame::Keyframe { sequence: 10 }), FrameDisposition::Apply);
    assert_eq!(receiver.commit(ScreenFrame::Delta { sequence: 13, base: 12 }), FrameDisposition::RequestKeyframe);
    assert_eq!(receiver.commit(ScreenFrame::Delta { sequence: 9, base: 8 }), FrameDisposition::IgnoreStale);
    assert_eq!(receiver.commit(ScreenFrame::Keyframe { sequence: 10 }), FrameDisposition::IgnoreStale);
    assert_eq!(receiver.applied(), Some(10));
    assert_eq!(receiver.commit(ScreenFrame::Keyframe { sequence: 15 }), FrameDisposition::Apply);
    assert_eq!(receiver.commit(ScreenFrame::Delta { sequence: 16, base: 15 }), FrameDisposition::Apply);
    assert_eq!(receiver.applied(), Some(16));
}

#[test]
fn rejecting_a_delta_does_not_poison_a_later_delta_with_the_correct_base() {
    let mut receiver = ScreenSequence::new();
    assert_eq!(receiver.commit(ScreenFrame::Keyframe { sequence: 0 }), FrameDisposition::Apply);
    assert_eq!(receiver.commit(ScreenFrame::Delta { sequence: 7, base: 5 }), FrameDisposition::RequestKeyframe);
    assert_eq!(receiver.commit(ScreenFrame::Delta { sequence: 8, base: 0 }), FrameDisposition::Apply);
    assert_eq!(receiver.commit(ScreenFrame::Delta { sequence: 8, base: 0 }), FrameDisposition::IgnoreStale);
}
