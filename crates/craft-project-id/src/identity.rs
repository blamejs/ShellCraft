//! The identity of a repository and the comparison of two identities.

use std::collections::BTreeSet;

use crate::roots::RootSet;
use crate::url::RemoteUrl;

/// What identifies a Git repository: its root commits, when they are known, and its normalized
/// remote URLs.
///
/// The roots are unknown for a shallow clone, for a repository with no commit yet, and while the first
/// walk of a large history is still running. Such an identity matches on its remotes alone. Git
/// reports the oldest commit of a shallow clone as one without a parent, so the caller checks for a
/// shallow clone (`git rev-parse --is-shallow-repository`) and passes `None` for it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    roots: Option<RootSet>,
    remotes: BTreeSet<RemoteUrl>,
}

/// How two identities compare, from [`Identity::compare`].
///
/// Remote URLs are local settings that any repository can change, and any repository can carry
/// another project's root commit, so every match other than [`Match::None`] says only that the
/// folders hold the same project if the user agrees. Deciding when to ask is the caller's policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Match {
    /// The two identities are of different projects.
    None,
    /// The root commit sets share a commit and at least one remote matches.
    RootsAndRemote,
    /// The root commit sets share a commit and at least one side has no remote.
    RootsOnly,
    /// The roots of at least one side are unknown, and at least one remote matches.
    RemoteOnly,
}

impl Identity {
    /// An identity from `roots` (`None` when they are unknown) and the repository's remotes. An
    /// empty root set counts as unknown.
    pub fn new(roots: Option<RootSet>, remotes: impl IntoIterator<Item = RemoteUrl>) -> Self {
        Self { roots: roots.filter(|r| !r.is_empty()), remotes: remotes.into_iter().collect() }
    }

    /// The root commits, when they are known.
    pub fn roots(&self) -> Option<&RootSet> {
        self.roots.as_ref()
    }

    /// The normalized remote URLs, sorted.
    pub fn remotes(&self) -> &BTreeSet<RemoteUrl> {
        &self.remotes
    }

    /// Compares this identity with `other`.
    ///
    /// When both root sets are known they must share a commit; a fork and its upstream share
    /// roots, so they then also need a common remote unless one side has none. A fork clone that
    /// has the upstream as a second remote therefore matches an upstream clone, and a fork clone
    /// with only its own remote does not. When either root set is unknown, a common remote is
    /// enough.
    pub fn compare(&self, other: &Identity) -> Match {
        let shared_remote = self.remotes.intersection(&other.remotes).next().is_some();
        match (&self.roots, &other.roots) {
            (Some(a), Some(b)) => {
                if !a.shares_root(b) {
                    Match::None
                } else if shared_remote {
                    Match::RootsAndRemote
                } else if self.remotes.is_empty() || other.remotes.is_empty() {
                    Match::RootsOnly
                } else {
                    Match::None
                }
            }
            _ if shared_remote => Match::RemoteOnly,
            _ => Match::None,
        }
    }
}
