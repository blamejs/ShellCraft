use craft_vault_relay::auth::{MAX_AUTHORIZATION_LEN, MAX_BODY_LEN, MAX_SKEW_SECS};
use craft_vault_relay::{
    AuthError, Authorization, DeviceId, Endpoint, Environment, Request, Route, VaultId, Verifier, body_hash, check_body_len, sign, signed_message,
};
use ed25519_dalek::{Signature, SigningKey, Verifier as _, VerifyingKey};

use crate::every_route;

const HOST: &str = "vault.example:8443";
const NOW: u64 = 1_800_000_000;

fn key() -> SigningKey {
    SigningKey::from_bytes(&[7; 32])
}

fn device() -> DeviceId {
    DeviceId::from_bytes([0x11; 16])
}

fn route() -> Route {
    Route::new(VaultId::from_bytes([0xa7; 16]), Endpoint::Append)
}

fn verifier() -> Result<Verifier, AuthError> {
    Verifier::new(Environment::Staging, HOST)
}

/// The header a device sends for `route` and `body`, signed for staging at `HOST`.
fn signed(route: &Route, body: &[u8], time: u64, counter: u64) -> Result<Authorization, AuthError> {
    let request = Request { environment: Environment::Staging, host: HOST, route, body_hash: body_hash(body) };
    sign(&key(), device(), &request, time, counter)
}

fn check(verifier: &Verifier, route: &Route, body: &[u8], auth: &Authorization, now: u64, last: u64) -> Result<(), AuthError> {
    verifier.check(route, body, auth, &key().verifying_key(), now, last)
}

#[test]
fn a_signed_request_is_accepted_through_its_header() -> Result<(), AuthError> {
    for route in every_route() {
        let auth = signed(&route, b"sealed", NOW, 42)?;
        let header = auth.header_value();
        assert!(header.len() <= MAX_AUTHORIZATION_LEN, "{header}");
        let read = Authorization::parse(&header)?;
        assert_eq!(read, auth);
        assert_eq!(check(&verifier()?, &route, b"sealed", &read, NOW, 41), Ok(()), "{}", route.path());
    }
    Ok(())
}

#[test]
fn a_change_to_any_signed_part_breaks_the_signature() -> Result<(), AuthError> {
    let route = route();
    let auth = signed(&route, b"sealed", NOW, 42)?;
    let other_route = Route::new(VaultId::from_bytes([0xa8; 16]), Endpoint::Append);
    let other_endpoint = Route::new(route.vault, Endpoint::PublishHead);
    let other_host = Verifier::new(Environment::Staging, "vault.example")?;
    let production = Verifier::new(Environment::Production, HOST)?;
    let cases: [(&str, Verifier, Route, &[u8], Authorization); 8] = [
        ("vault", verifier()?, other_route, b"sealed", auth),
        ("endpoint", verifier()?, other_endpoint, b"sealed", auth),
        ("body", verifier()?, route, b"sealeD", auth),
        ("host", other_host, route, b"sealed", auth),
        ("environment", production, route, b"sealed", auth),
        ("device", verifier()?, route, b"sealed", Authorization { device: DeviceId::from_bytes([0x12; 16]), ..auth }),
        ("time", verifier()?, route, b"sealed", Authorization { time: NOW + 1, ..auth }),
        ("counter", verifier()?, route, b"sealed", Authorization { counter: 43, ..auth }),
    ];
    for (part, verifier, route, body, auth) in cases {
        assert_eq!(check(&verifier, &route, body, &auth, NOW, 0), Err(AuthError::BadSignature), "changed {part}");
    }
    // Heads, objects and wraps each have two routes with the same path and different methods.
    let routes = every_route();
    let mut same_path = 0;
    for signed_for in &routes {
        for other in routes.iter().filter(|r| r.path() == signed_for.path() && r.method() != signed_for.method()) {
            same_path += 1;
            let auth = signed(signed_for, b"sealed", NOW, 42)?;
            assert_eq!(check(&verifier()?, other, b"sealed", &auth, NOW, 0), Err(AuthError::BadSignature), "changed method on {}", other.path());
        }
    }
    assert_eq!(same_path, 6);
    Ok(())
}

#[test]
fn a_request_signed_by_another_key_is_refused() -> Result<(), AuthError> {
    let route = route();
    let auth = signed(&route, b"sealed", NOW, 1)?;
    let other = SigningKey::from_bytes(&[8; 32]).verifying_key();
    assert_eq!(verifier()?.check(&route, b"sealed", &auth, &other, NOW, 0), Err(AuthError::BadSignature));
    Ok(())
}

#[test]
fn a_signature_by_a_small_order_key_is_refused() -> Result<(), AuthError> {
    let route = route();
    let request = Request { environment: Environment::Staging, host: HOST, route: &route, body_hash: body_hash(b"sealed") };
    // The identity point as the key: R = B, the base point, with s = 1 satisfies the plain
    // verification equation for every message.
    let mut identity = [0; 32];
    identity[0] = 1;
    let key = VerifyingKey::from_bytes(&identity).unwrap();
    let mut signature = [0; 64];
    signature[..32].fill(0x66);
    signature[0] = 0x58;
    signature[32] = 1;
    let message = signed_message(&request, device(), NOW, 1)?;
    assert!(key.verify(&message, &Signature::from_bytes(&signature)).is_ok(), "the plain check accepts it");
    let auth = Authorization { device: device(), time: NOW, counter: 1, signature };
    assert_eq!(verifier()?.check(&route, b"sealed", &auth, &key, NOW, 0), Err(AuthError::BadSignature));
    Ok(())
}

#[test]
fn a_counter_must_rise_past_the_last_one_stored() -> Result<(), AuthError> {
    let route = route();
    for (counter, last) in [(5, 5), (4, 5), (0, 0)] {
        let auth = signed(&route, b"", NOW, counter)?;
        assert_eq!(check(&verifier()?, &route, b"", &auth, NOW, last), Err(AuthError::Replayed { counter, last }), "{counter} after {last}");
    }
    // A device's lost requests leave gaps, which are accepted.
    for (counter, last) in [(6, 5), (100, 5), (1, 0)] {
        let auth = signed(&route, b"", NOW, counter)?;
        assert_eq!(check(&verifier()?, &route, b"", &auth, NOW, last), Ok(()), "{counter} after {last}");
    }
    Ok(())
}

#[test]
fn a_bad_signature_is_reported_before_the_counter() -> Result<(), AuthError> {
    let route = route();
    let mut auth = signed(&route, b"", NOW, 3)?;
    auth.signature[0] ^= 1;
    assert_eq!(check(&verifier()?, &route, b"", &auth, NOW, 10), Err(AuthError::BadSignature));
    Ok(())
}

#[test]
fn a_bad_signature_is_reported_before_the_time() -> Result<(), AuthError> {
    let route = route();
    let other = SigningKey::from_bytes(&[8; 32]).verifying_key();
    for time in [NOW - MAX_SKEW_SECS - 1, NOW + MAX_SKEW_SECS + 1, 0, u64::MAX] {
        let mut auth = signed(&route, b"", time, 1)?;
        assert_eq!(verifier()?.check(&route, b"", &auth, &other, NOW, 0), Err(AuthError::BadSignature), "another key at {time}");
        auth.signature[0] ^= 1;
        assert_eq!(check(&verifier()?, &route, b"", &auth, NOW, 0), Err(AuthError::BadSignature), "changed signature at {time}");
    }
    Ok(())
}

#[test]
fn a_request_outside_the_allowed_skew_is_refused() -> Result<(), AuthError> {
    let route = route();
    for time in [NOW - MAX_SKEW_SECS, NOW + MAX_SKEW_SECS] {
        assert_eq!(check(&verifier()?, &route, b"", &signed(&route, b"", time, 1)?, NOW, 0), Ok(()), "{time}");
    }
    for time in [NOW - MAX_SKEW_SECS - 1, NOW + MAX_SKEW_SECS + 1, 0, u64::MAX] {
        let auth = signed(&route, b"", time, 1)?;
        assert_eq!(check(&verifier()?, &route, b"", &auth, NOW, 0), Err(AuthError::Stale { time, now: NOW }), "{time}");
    }
    let tight = verifier()?.with_max_skew(10);
    assert!(matches!(check(&tight, &route, b"", &signed(&route, b"", NOW - 11, 1)?, NOW, 0), Err(AuthError::Stale { .. })));
    Ok(())
}

#[test]
fn a_body_over_the_limit_is_refused() -> Result<(), AuthError> {
    let route = route();
    let body = vec![0x5a; MAX_BODY_LEN + 1];
    let auth = signed(&route, &body, NOW, 1)?;
    assert_eq!(check(&verifier()?, &route, &body, &auth, NOW, 0), Err(AuthError::BodyTooLarge { len: body.len() }));
    // The length alone gives the same answer, with no key and no signature.
    assert_eq!(check_body_len(body.len()), Err(AuthError::BodyTooLarge { len: body.len() }));
    assert_eq!(check_body_len(MAX_BODY_LEN), Ok(()));
    let body = &body[..MAX_BODY_LEN];
    assert_eq!(check(&verifier()?, &route, body, &signed(&route, body, NOW, 1)?, NOW, 0), Ok(()));
    Ok(())
}

#[test]
fn only_a_lowercase_host_name_is_signed_or_served() {
    let route = route();
    for host in ["", "Vault.example", "vault.example/", "vault example", "vault.example\u{0}", &"a".repeat(256)] {
        assert_eq!(Verifier::new(Environment::Production, host), Err(AuthError::BadHost), "{host:?}");
        let request = Request { environment: Environment::Production, host, route: &route, body_hash: body_hash(b"") };
        assert_eq!(sign(&key(), device(), &request, NOW, 1), Err(AuthError::BadHost), "{host:?}");
    }
}

#[test]
fn only_the_one_written_form_of_a_header_is_read() -> Result<(), AuthError> {
    let header = signed(&route(), b"", NOW, 42)?.header_value();
    let other_spellings = [
        header.replacen("CraftVault ", "craftvault ", 1),
        header.replacen("CraftVault ", "CraftVault  ", 1),
        header.replacen("CraftVault ", "", 1),
        header.replacen(",time=", ", time=", 1),
        header.replacen("time=", "time=0", 1),
        header.replacen("counter=42", "counter=042", 1),
        header.replacen("counter=42", "counter=+42", 1),
        header.replacen("counter=42", "counter=", 1),
        header.replacen("counter=42", "counter=18446744073709551616", 1),
        header.replacen("device=11", "device=1", 1),
        header.replacen("device=11", "device=1A", 1),
        format!("{}F", &header[..header.len() - 1]),
        format!("{header},extra=1"),
        format!("{header},"),
        header.replacen(",counter=42", "", 1),
        // The fields in another order.
        header.replacen(",time=", ",swap=", 1).replacen(",counter=", ",time=", 1).replacen(",swap=", ",counter=", 1),
    ];
    for value in &other_spellings {
        assert_eq!(Authorization::parse(value), Err(AuthError::Malformed), "{value}");
    }
    assert!(Authorization::parse(&header).is_ok(), "the written form is read");
    Ok(())
}

#[test]
fn the_longest_header_fits_the_limit() -> Result<(), AuthError> {
    let auth = signed(&route(), b"", u64::MAX, u64::MAX)?;
    let header = auth.header_value();
    assert!(header.len() <= MAX_AUTHORIZATION_LEN, "{header}");
    // The largest time and counter are read back whole.
    assert_eq!(Authorization::parse(&header)?, auth);
    Ok(())
}

/// Hexadecimal digits as bytes.
fn hex(digits: &str) -> Vec<u8> {
    digits.as_bytes().chunks(2).filter_map(|pair| std::str::from_utf8(pair).ok().and_then(|p| u8::from_str_radix(p, 16).ok())).collect()
}

#[test]
fn the_signed_bytes_and_the_header_keep_their_layout() -> Result<(), AuthError> {
    let route = route();
    let request = Request { environment: Environment::Staging, host: HOST, route: &route, body_hash: body_hash(b"") };
    let path = "/v1/vaults/a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7/entries";
    let mut expected = b"craft-vault-relay request\0".to_vec();
    expected.extend_from_slice(&[0, 1]);
    expected.extend_from_slice(b"\0\x07staging");
    expected.extend_from_slice(b"\0\x12vault.example:8443");
    expected.extend_from_slice(b"\0\x04POST");
    expected.extend_from_slice(&[0, path.len() as u8]);
    expected.extend_from_slice(path.as_bytes());
    // The BLAKE3 hash of no bytes.
    expected.extend_from_slice(&hex("af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"));
    expected.extend_from_slice(&NOW.to_be_bytes());
    expected.extend_from_slice(&42u64.to_be_bytes());
    expected.extend_from_slice(&[0x11; 16]);
    assert_eq!(signed_message(&request, device(), NOW, 42)?, expected);
    // Ed25519 signatures are deterministic, so the header for a fixed key and request is fixed too.
    let header = sign(&key(), device(), &request, NOW, 42)?.header_value();
    assert_eq!(
        header,
        "CraftVault device=11111111111111111111111111111111,time=1800000000,counter=42,signature=\
         8a248093fa13cca6de84b922230fb85e8fe425eeff1935335d5fe2569120bf53\
         aca4278633ce40d178a72ceb8948d71453af9559cf45085ff00c411e7910f50d"
    );
    Ok(())
}
