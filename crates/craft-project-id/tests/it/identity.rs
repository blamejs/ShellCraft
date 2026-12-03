use craft_project_id::{Identity, Match, RemoteUrl, RootSet, normalize_remote};

use crate::roots::id;

#[cfg(test)]
fn remote(text: &str) -> RemoteUrl {
    normalize_remote(text).unwrap()
}

fn roots(ids: &[u8]) -> Option<RootSet> {
    Some(ids.iter().map(|&n| id(n)).collect())
}

const UPSTREAM: &str = "https://example.com/team/app.git";
const FORK: &str = "git@example.com:someone/app.git";

#[test]
fn clones_on_either_side_of_a_subtree_merge_are_one_project() {
    let before = Identity::new(roots(&[1]), [remote(UPSTREAM)]);
    let after = Identity::new(roots(&[1, 2]), [remote("git@example.com:team/app")]);
    assert_eq!(before.compare(&after), Match::RootsAndRemote);
    assert_eq!(after.compare(&before), Match::RootsAndRemote);
}

#[test]
fn a_fork_clone_with_the_upstream_remote_matches_the_upstream_clone() {
    let upstream = Identity::new(roots(&[1]), [remote(UPSTREAM)]);
    let fork_clone = Identity::new(roots(&[1]), [remote(FORK), remote(UPSTREAM)]);
    assert_eq!(fork_clone.compare(&upstream), Match::RootsAndRemote);

    // Without a shared remote, shared history alone does not make a fork the same project.
    let fork_only = Identity::new(roots(&[1]), [remote(FORK)]);
    assert_eq!(fork_only.compare(&upstream), Match::None);
}

#[test]
fn a_repository_without_remotes_matches_on_a_shared_root() {
    let known = Identity::new(roots(&[1, 3]), [remote(UPSTREAM)]);
    let no_remote = Identity::new(roots(&[3]), []);
    assert_eq!(no_remote.compare(&known), Match::RootsOnly);
    assert_eq!(known.compare(&no_remote), Match::RootsOnly);
    assert_eq!(Identity::new(roots(&[4]), []).compare(&known), Match::None);
}

#[test]
fn a_shallow_clone_matches_on_its_remote() {
    let known = Identity::new(roots(&[1]), [remote(UPSTREAM)]);
    let shallow = Identity::new(None, [remote("ssh://git@example.com/team/app")]);
    assert_eq!(shallow.compare(&known), Match::RemoteOnly);
    assert_eq!(known.compare(&shallow), Match::RemoteOnly);
    assert_eq!(Identity::new(None, [remote(FORK)]).compare(&known), Match::None);
    assert_eq!(Identity::new(None, []).compare(&Identity::new(None, [])), Match::None);
}

#[test]
fn an_empty_root_set_counts_as_unknown() {
    let empty = Identity::new(Some(RootSet::new()), [remote(UPSTREAM)]);
    assert!(empty.roots().is_none());
    let known = Identity::new(roots(&[1]), [remote(UPSTREAM)]);
    assert_eq!(empty.compare(&known), Match::RemoteOnly);
}
