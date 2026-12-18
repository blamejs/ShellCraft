//! Account identity: which saved account a sign-in belongs to.

use crate::id::{AccountId, IdError, ProviderId, check};

/// The identity of a signed-in account.
///
/// It is built only from identifiers the provider returned at sign-in: the id of the user or
/// account (`subject`) and, where the provider has one, the id of the organization or workspace
/// the sign-in is for (`tenant`). Never build it from a token, from anything derived from a
/// token, or from an email address alone, which several accounts can share.
///
/// Two keys are equal only when the provider, the subject and the tenant are all equal, so one
/// user signed in to two workspaces is two accounts.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IdentityKey {
    provider: ProviderId,
    subject: Box<str>,
    tenant: Option<Box<str>>,
}

impl IdentityKey {
    /// The identity of `subject` (in `tenant`, when the provider returned one) at `provider`.
    ///
    /// `subject` and `tenant` follow the same rules as [`AccountId::new`].
    pub fn new(provider: ProviderId, subject: &str, tenant: Option<&str>) -> Result<Self, IdError> {
        check(subject)?;
        if let Some(tenant) = tenant {
            check(tenant)?;
        }
        Ok(Self { provider, subject: subject.into(), tenant: tenant.map(Into::into) })
    }

    /// The provider the identity belongs to.
    pub fn provider(&self) -> &ProviderId {
        &self.provider
    }

    /// The id of the user or account.
    pub fn subject(&self) -> &str {
        &self.subject
    }

    /// The id of the organization or workspace, when the provider returned one.
    pub fn tenant(&self) -> Option<&str> {
        self.tenant.as_deref()
    }
}

/// A saved account, as [`match_sign_in`] sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnownAccount<'a> {
    /// The account's id.
    pub account: &'a AccountId,
    /// The provider entry the account signs in to.
    pub provider: &'a ProviderId,
    /// The identity its last sign-in returned, or `None` when the provider returned no
    /// identifiers and the account was given only its own id.
    pub identity: Option<&'a IdentityKey>,
}

/// A sign-in that just finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignIn<'a> {
    /// The provider returned identifiers.
    Identified(&'a IdentityKey),
    /// The provider returned no identifiers.
    Anonymous(&'a ProviderId),
}

impl SignIn<'_> {
    fn provider(&self) -> &ProviderId {
        match self {
            Self::Identified(key) => key.provider(),
            Self::Anonymous(provider) => provider,
        }
    }
}

/// Which saved account a sign-in belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInMatch {
    /// The sign-in is for this saved account: its login session is replaced.
    Existing(AccountId),
    /// The sign-in is for an account that is not saved yet.
    New,
    /// The sign-in cannot be matched. The user chooses whether it replaces one of these accounts,
    /// listed in the order they were given, or is a new account.
    Ask(Vec<AccountId>),
}

/// Which of `known` a finished sign-in belongs to.
///
/// - A sign-in with identifiers matches the account whose identity equals them. When more than
///   one does, the first in `known` order is used.
/// - A sign-in with identifiers that match no account, while the same provider has accounts that
///   were saved without identifiers, could be one of those: the user is asked, with those
///   accounts as the choices.
/// - A sign-in without identifiers cannot be matched when the provider has saved accounts: the
///   user is asked, with every account of the provider as the choices.
/// - Otherwise the sign-in is a new account.
///
/// Accounts of other providers are never matched or offered.
pub fn match_sign_in<'a>(known: impl IntoIterator<Item = KnownAccount<'a>>, sign_in: SignIn<'_>) -> SignInMatch {
    let provider = sign_in.provider();
    let mut choices = Vec::new();
    for known in known.into_iter().filter(|k| k.provider == provider) {
        match (sign_in, known.identity) {
            (SignIn::Identified(key), Some(identity)) if identity == key => return SignInMatch::Existing(known.account.clone()),
            (SignIn::Identified(_), Some(_)) => {}
            (SignIn::Identified(_), None) | (SignIn::Anonymous(_), _) => choices.push(known.account.clone()),
        }
    }
    if choices.is_empty() { SignInMatch::New } else { SignInMatch::Ask(choices) }
}
