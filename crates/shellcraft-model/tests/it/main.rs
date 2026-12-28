use shellcraft_model::SessionTransition::{Changed, Invalid, Unchanged};
use shellcraft_model::{SessionEnd, SessionEvent, SessionId, SessionLifecycle, SessionPhase};
use uuid::Uuid;

const SESSION: &str = "936da01f-9abd-4d9d-80c7-02af85c822a8";

#[test]
fn session_identity_round_trips() {
    let id = SESSION.parse::<SessionId>().unwrap();
    assert_eq!(id.to_string(), SESSION);
    assert_eq!(*id.as_uuid(), SESSION.parse::<Uuid>().unwrap());
    assert_eq!(SessionId::from_uuid(*id.as_uuid()), id);
    assert!("invalid-session".parse::<SessionId>().is_err());
}

#[test]
fn replacing_a_host_preserves_the_session_identity() {
    let id = SESSION.parse().unwrap();
    let mut session = SessionLifecycle::new(id);
    assert_eq!(session.phase(), SessionPhase::Starting);
    assert_eq!(session.apply(SessionEvent::RecoveryStarted), Invalid);
    assert_eq!(session.apply(SessionEvent::HostRecovered), Invalid);
    assert_eq!(session.apply(SessionEvent::HostStarted), Changed);
    assert_eq!(session.apply(SessionEvent::HostStarted), Unchanged);
    assert_eq!(session.phase(), SessionPhase::Live);
    assert_eq!(session.apply(SessionEvent::RecoveryStarted), Changed);
    assert_eq!(session.apply(SessionEvent::RecoveryStarted), Unchanged);
    assert_eq!(session.apply(SessionEvent::HostStarted), Invalid);
    assert_eq!(session.phase(), SessionPhase::Recovering);
    assert_eq!(session.apply(SessionEvent::HostRecovered), Changed);
    assert_eq!(session.apply(SessionEvent::HostRecovered), Unchanged);
    assert_eq!(session.phase(), SessionPhase::Live);
    assert_eq!(session.id(), id);
}

#[test]
fn host_loss_cannot_revive_an_ended_session() {
    let mut session = SessionLifecycle::new(SESSION.parse().unwrap());
    let loss = SessionEvent::Ended(SessionEnd::HostUnavailable);
    assert_eq!(session.apply(SessionEvent::HostStarted), Changed);
    assert_eq!(session.apply(SessionEvent::RecoveryStarted), Changed);
    assert_eq!(session.apply(loss), Changed);
    assert_eq!(session.apply(loss), Unchanged);
    assert_eq!(session.apply(SessionEvent::HostStarted), Invalid);
    assert_eq!(session.apply(SessionEvent::RecoveryStarted), Invalid);
    assert_eq!(session.apply(SessionEvent::HostRecovered), Invalid);
    assert_eq!(session.apply(SessionEvent::Ended(SessionEnd::ProcessExited { code: None })), Invalid);
    assert_eq!(session.phase(), SessionPhase::Ended(SessionEnd::HostUnavailable));
}

#[test]
fn the_process_can_exit_during_startup() {
    let mut session = SessionLifecycle::new(SESSION.parse().unwrap());
    let status = SessionEnd::ProcessExited { code: Some(23) };
    assert_eq!(session.apply(SessionEvent::Ended(status)), Changed);
    assert_eq!(session.apply(SessionEvent::HostStarted), Invalid);
    assert_eq!(session.phase(), SessionPhase::Ended(status));
}
