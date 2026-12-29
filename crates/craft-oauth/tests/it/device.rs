//! Deterministic RFC 8628 timing and response tests.

use std::time::{Duration, Instant};

use craft_oauth::{DeviceEndpoints, DeviceFlow, DevicePoll, Error, Field, TokenRequest, Tokens, parse_token_response};

const TOKEN: &str = "https://auth.example/token";
const VERIFY: &str = "https://login.example";
const RESPONSE: &[u8] = br#"{
    "device_code":"dev\u0069ce with \u002B symbols",
    "user_code":"ABCD-0123",
    "verification_uri":"https://LOGIN.example:443/verify",
    "verification_uri_complete":"https://unused.example/complete",
    "expires_in":120
}"#;

fn endpoints() -> DeviceEndpoints {
    DeviceEndpoints::new("https://auth.example/device", TOKEN, VERIFY, "sample client", &["profile", "events"]).unwrap()
}

fn send(flow: &mut DeviceFlow, at: Instant) -> TokenRequest {
    let DevicePoll::Send(request) = flow.poll(at).unwrap() else { panic!("the poll was scheduled") };
    request
}

fn wait(flow: &mut DeviceFlow, now: Instant, expected: Instant) {
    let DevicePoll::WaitUntil(ready) = flow.poll(now).unwrap() else { panic!("the poll was sent early") };
    assert_eq!(ready, expected);
}

fn refused(code: &str) -> Result<Tokens, Error> {
    let reply = format!("{{\"error\":\"{code}\"}}");
    parse_token_response(400, reply.as_bytes())
}

#[test]
fn device_grant_paces_pending_slowdown_and_timeout_until_approval() {
    let endpoints = endpoints();
    let start = endpoints.authorization_request();
    assert_eq!(start.url(), "https://auth.example/device");
    assert_eq!(start.content_type(), "application/x-www-form-urlencoded");
    assert_eq!(start.body(), "client_id=sample+client&scope=profile+events");

    let now = Instant::now();
    let at = |seconds| now + Duration::from_secs(seconds);
    let mut flow = endpoints.accept_authorization(200, RESPONSE, now).unwrap();
    assert_eq!(flow.verification_uri(), "https://LOGIN.example:443/verify");
    assert_eq!(flow.user_code(), "ABCD-0123");
    assert_eq!(flow.expires_at(), at(120));
    wait(&mut flow, at(4), at(5));
    let request = send(&mut flow, at(5));
    assert_eq!(request.url(), TOKEN);
    assert_eq!(
        request.expose_body(),
        "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code&device_code=device+with+%2B+symbols&client_id=sample+client"
    );
    assert!(matches!(flow.poll(at(5)), Err(Error::DevicePollState)));
    assert!(flow.complete_poll(at(6), refused("authorization_pending")).unwrap().is_none());
    wait(&mut flow, at(10), at(11));
    send(&mut flow, at(11));
    assert!(flow.complete_poll(at(11), refused("slow_down")).unwrap().is_none());
    wait(&mut flow, at(20), at(21));
    send(&mut flow, at(21));
    assert!(flow.complete_poll(at(21), Err(Error::Timeout)).unwrap().is_none());
    wait(&mut flow, at(40), at(41));
    send(&mut flow, at(41));
    let reply = parse_token_response(200, br#"{"access_token":"synthetic-token","token_type":"Bearer"}"#);
    let tokens = flow.complete_poll(at(42), reply).unwrap().unwrap();
    assert_eq!(tokens.access().expose_secret(), "synthetic-token");
    assert!(matches!(flow.poll(at(42)), Err(Error::DevicePollState)));
}

#[test]
fn device_grant_expires_at_its_deadline_and_stops_on_terminal_results() {
    let endpoints = endpoints();
    let now = Instant::now();
    let next = now + Duration::from_secs(5);
    for (code, expected) in [("access_denied", Error::DeviceDenied), ("expired_token", Error::DeviceExpired), ("unknown", Error::Status(400))] {
        let mut flow = endpoints.accept_authorization(200, RESPONSE, now).unwrap();
        send(&mut flow, next);
        assert!(matches!(flow.complete_poll(next, refused(code)), Err(error) if error == expected));
        assert!(matches!(flow.poll(next), Err(Error::DevicePollState)));
    }
    let mut cancelled = endpoints.accept_authorization(200, RESPONSE, now).unwrap();
    send(&mut cancelled, next);
    cancelled.stop();
    assert!(matches!(cancelled.complete_poll(next, Err(Error::Timeout)), Err(Error::DevicePollState)));

    let mut expired = endpoints.accept_authorization(200, RESPONSE, now).unwrap();
    let deadline = expired.expires_at();
    send(&mut expired, next);
    assert!(matches!(expired.complete_poll(deadline, refused("authorization_pending")), Err(Error::DeviceExpired)));
    assert!(matches!(expired.poll(deadline), Err(Error::DevicePollState)));

    let mut short = endpoints
        .accept_authorization(200, br#"{"device_code":"d","user_code":"u","verification_uri":"https://login.example","expires_in":2}"#, now)
        .unwrap();
    let deadline = short.expires_at();
    wait(&mut short, now, deadline);
    assert!(matches!(short.poll(deadline), Err(Error::DeviceExpired)));
}

#[test]
fn device_authorization_validates_endpoints_and_ignores_optional_complete_url() {
    let now = Instant::now();
    let endpoints = endpoints();
    let wrong_origin = br#"{"device_code":"d","user_code":"u","verification_uri":"https://login.example:444","expires_in":120}"#;
    assert!(matches!(endpoints.accept_authorization(200, wrong_origin, now), Err(Error::Invalid(Field::VerificationUrl))));
    let duplicate_code = br#"{"device_code":"1","device_code":"2","user_code":"u","verification_uri":"https://login.example","expires_in":120}"#;
    assert!(matches!(endpoints.accept_authorization(200, duplicate_code, now), Err(Error::BadDeviceResponse)));
    let invalid_escape = br#"{"device_code":"\uD800","user_code":"u","verification_uri":"https://login.example","expires_in":120}"#;
    assert!(matches!(endpoints.accept_authorization(200, invalid_escape, now), Err(Error::BadDeviceResponse)));
    let not_a_code = br#"{"device_code":42,"user_code":"u","verification_uri":"https://login.example","expires_in":120}"#;
    assert!(matches!(endpoints.accept_authorization(200, not_a_code, now), Err(Error::BadDeviceResponse)));
    assert!(matches!(endpoints.accept_authorization(200, b"[]", now), Err(Error::BadDeviceResponse)));
    assert!(matches!(endpoints.accept_authorization(200, &vec![b' '; 65_537], now), Err(Error::TooLarge)));
    assert!(matches!(
        DeviceEndpoints::new("https://auth.example/device?client%5fid=other", TOKEN, VERIFY, "client", &[]),
        Err(Error::Invalid(Field::DeviceAuthorizationUrl))
    ));
    assert!(matches!(
        DeviceEndpoints::new("https://auth.example/device", "https://auth.example/token?device_code=d", VERIFY, "client", &[]),
        Err(Error::Invalid(Field::TokenUrl))
    ));
}

#[test]
fn device_verification_accepts_an_equivalent_ipv6_origin() {
    let endpoints = DeviceEndpoints::new("https://auth.example/device", TOKEN, "https://[2001:0db8:0:0:0:0:0:1]", "fixture", &[]).unwrap();
    let response = br#"{"device_code":"d","user_code":"u","verification_uri":"https://[2001:db8::1]:443/verify","expires_in":120}"#;
    let flow = endpoints.accept_authorization(200, response, Instant::now()).unwrap();
    assert_eq!(flow.verification_uri(), "https://[2001:db8::1]:443/verify");
}
