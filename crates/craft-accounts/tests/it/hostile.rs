//! Damaged identifiers are refused for the documented reason, and any identifier that is accepted
//! reads back unchanged.

// craft-testkit's hostile-input sweep is native only.
#![cfg(not(target_arch = "wasm32"))]

use craft_accounts::{AccountId, IdError, IdentityKey, MAX_ID_LEN, MeterId, ProviderId};
use craft_testkit::hostile::{HammerConfig, hammer};

/// A subject and a tenant separated by `/`, characters of two, three and four bytes, an identifier
/// of exactly `MAX_ID_LEN` bytes, and a tenant of exactly `MAX_ID_LEN` bytes. Each of the last two
/// ends in a two-byte character, so a truncation inside it reads as a replacement character and
/// makes the identifier one byte too long.
fn seeds() -> [String; 4] {
    let longest = format!("{}\u{e9}", "x".repeat(MAX_ID_LEN - 2));
    ["user_01HXYZ/org-4f2a".to_owned(), "caf\u{e9} \u{2192} \u{1f9a6}/t".to_owned(), longest.clone(), format!("u/{longest}")]
}

/// The documented rules, in the documented order: empty, too long, then a control character.
fn rule(value: &str) -> Result<(), IdError> {
    if value.is_empty() {
        Err(IdError::Empty)
    } else if value.len() > MAX_ID_LEN {
        Err(IdError::TooLong { len: value.len() })
    } else if value.chars().any(char::is_control) {
        Err(IdError::Control)
    } else {
        Ok(())
    }
}

fn check(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    let want = rule(&text).map(|()| text.to_string());
    assert_eq!(ProviderId::new(&text).map(|id| id.to_string()), want, "a provider id breaks the rules");
    assert_eq!(AccountId::new(&text).map(|id| id.as_str().to_owned()), want, "an account id breaks the rules");
    assert_eq!(MeterId::new(&text).map(|id| id.as_str().to_owned()), want, "a meter id breaks the rules");

    // The whole text as the subject without a tenant and with one, then the text split at its
    // first `/` into subject and tenant.
    check_key(&text, None);
    check_key(&text, Some("tenant"));
    if let Some((subject, tenant)) = text.split_once('/') {
        check_key(subject, Some(tenant));
    }
}

fn check_key(subject: &str, tenant: Option<&str>) {
    let provider = ProviderId::new("provider").unwrap();
    let want = rule(subject).and_then(|()| tenant.map_or(Ok(()), rule));
    match IdentityKey::new(provider.clone(), subject, tenant) {
        Ok(key) => {
            assert_eq!(want, Ok(()), "an identity key breaks the rules");
            assert_eq!((key.provider(), key.subject(), key.tenant()), (&provider, subject, tenant), "an identity key does not read back");
        }
        Err(error) => assert_eq!(Err(error), want, "an identity key is refused for the wrong reason"),
    }
}

#[test]
fn damaged_identifiers_are_refused_for_the_documented_reason() {
    for (i, seed) in seeds().iter().enumerate() {
        assert!(seed.split('/').all(|part| rule(part).is_ok()), "seed {i} holds a refused identifier");
        hammer(&HammerConfig::new(&format!("craft-accounts id seed {i}"), 4_000), seed.as_bytes(), check);
    }
}
