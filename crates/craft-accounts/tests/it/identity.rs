use craft_accounts::{AccountId, IdError, IdentityKey, KnownAccount, MAX_ID_LEN, ProviderId, SignIn, SignInMatch, match_sign_in};

fn provider(name: &str) -> ProviderId {
    ProviderId::new(name).unwrap()
}

fn account(name: &str) -> AccountId {
    AccountId::new(name).unwrap()
}

fn key(p: &str, subject: &str, tenant: Option<&str>) -> IdentityKey {
    IdentityKey::new(provider(p), subject, tenant).unwrap()
}

struct Saved {
    account: AccountId,
    provider: ProviderId,
    identity: Option<IdentityKey>,
}

fn saved_account(a: &str, p: &str, identity: Option<IdentityKey>) -> Saved {
    Saved { account: account(a), provider: provider(p), identity }
}

fn known(saved: &[Saved]) -> impl Iterator<Item = KnownAccount<'_>> {
    saved.iter().map(|s| KnownAccount { account: &s.account, provider: &s.provider, identity: s.identity.as_ref() })
}

#[test]
fn a_sign_in_matches_the_account_with_the_same_identity_only() {
    let saved = [
        saved_account("one", "alpha", Some(key("alpha", "user-1", Some("org-1")))),
        saved_account("two", "alpha", Some(key("alpha", "user-1", Some("org-2")))),
        saved_account("three", "beta", Some(key("beta", "user-1", Some("org-1")))),
    ];
    let same = key("alpha", "user-1", Some("org-2"));
    assert_eq!(match_sign_in(known(&saved), SignIn::Identified(&same)), SignInMatch::Existing(account("two")));
    // The same user in another workspace, or with no workspace, is another account.
    let other_org = key("alpha", "user-1", Some("org-3"));
    assert_eq!(match_sign_in(known(&saved), SignIn::Identified(&other_org)), SignInMatch::New);
    let no_org = key("alpha", "user-1", None);
    assert_eq!(match_sign_in(known(&saved), SignIn::Identified(&no_org)), SignInMatch::New);
    // The same identifiers at another provider are another account.
    let gamma = key("gamma", "user-1", Some("org-1"));
    assert_eq!(match_sign_in(known(&saved), SignIn::Identified(&gamma)), SignInMatch::New);
}

#[test]
fn a_sign_in_that_cannot_be_matched_asks_with_the_provider_accounts_it_could_be() {
    let saved = [
        saved_account("one", "alpha", Some(key("alpha", "user-1", None))),
        saved_account("two", "alpha", None),
        saved_account("three", "beta", None),
        saved_account("four", "alpha", None),
    ];
    // Identifiers that match no account could belong to an account saved without them.
    let new_user = key("alpha", "user-9", None);
    assert_eq!(match_sign_in(known(&saved), SignIn::Identified(&new_user)), SignInMatch::Ask(vec![account("two"), account("four")]));
    // A match wins even when accounts without identifiers come first.
    let user_1 = key("alpha", "user-1", None);
    let reordered = [saved_account("two", "alpha", None), saved_account("one", "alpha", Some(user_1.clone()))];
    assert_eq!(match_sign_in(known(&reordered), SignIn::Identified(&user_1)), SignInMatch::Existing(account("one")));
    // A sign-in without identifiers could be any account of its provider.
    let alpha = provider("alpha");
    assert_eq!(match_sign_in(known(&saved), SignIn::Anonymous(&alpha)), SignInMatch::Ask(vec![account("one"), account("two"), account("four")]));
    let gamma = provider("gamma");
    assert_eq!(match_sign_in(known(&saved), SignIn::Anonymous(&gamma)), SignInMatch::New);
}

#[test]
fn identifiers_must_be_short_printable_and_non_empty() {
    let longest = "a".repeat(MAX_ID_LEN);
    assert!(AccountId::new(&longest).is_ok());
    assert_eq!(AccountId::new(&format!("{longest}a")), Err(IdError::TooLong { len: MAX_ID_LEN + 1 }));
    assert_eq!(ProviderId::new(""), Err(IdError::Empty));
    assert_eq!(IdentityKey::new(provider("alpha"), "user\n1", None), Err(IdError::Control));
    assert_eq!(IdentityKey::new(provider("alpha"), "user-1", Some("")), Err(IdError::Empty));
    // A multi-byte character counts by its bytes.
    let wide = "é".repeat(MAX_ID_LEN / 2 + 1);
    assert!(matches!(AccountId::new(&wide), Err(IdError::TooLong { .. })));
}
