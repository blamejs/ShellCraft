#![no_main]

use craft_accounts::{AccountId, IdentityKey, MAX_ID_LEN, MeterId, ProviderId};
use libfuzzer_sys::fuzz_target;

// Every identifier constructor. An identifier that is accepted is non-empty, at most MAX_ID_LEN
// bytes, free of control characters, and reads back unchanged. An identity key is built with the
// whole text as its subject, without a tenant and with one, and again with the text split at its
// first `/` into subject and tenant.
fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    assert_eq!(ProviderId::new(text).ok().map(|id| id.to_string()), valid(text).then(|| text.to_owned()));
    assert_eq!(AccountId::new(text).ok().map(|id| id.as_str().to_owned()), valid(text).then(|| text.to_owned()));
    assert_eq!(MeterId::new(text).ok().map(|id| id.as_str().to_owned()), valid(text).then(|| text.to_owned()));
    check_key(text, None);
    check_key(text, Some("tenant"));
    if let Some((subject, tenant)) = text.split_once('/') {
        check_key(subject, Some(tenant));
    }
});

fn valid(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_ID_LEN && !s.chars().any(char::is_control)
}

fn check_key(subject: &str, tenant: Option<&str>) {
    let Ok(provider) = ProviderId::new("provider") else { return };
    let key = IdentityKey::new(provider, subject, tenant);
    assert_eq!(key.is_ok(), valid(subject) && tenant.is_none_or(valid));
    if let Ok(key) = key {
        assert_eq!((key.subject(), key.tenant()), (subject, tenant));
    }
}
