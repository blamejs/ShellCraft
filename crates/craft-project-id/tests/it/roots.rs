use std::panic::{AssertUnwindSafe, catch_unwind};

use craft_project_id::{CommitId, CommitIdError, RootRecord, RootSet, WalkPlan};

/// A SHA-1 id whose bytes are all `n`.
#[cfg(test)]
pub fn id(n: u8) -> CommitId {
    CommitId::from_bytes(&[n; 20]).unwrap()
}

#[test]
fn sets_share_a_root_only_when_a_commit_is_in_both() {
    let a: RootSet = [id(1), id(5), id(9)].into_iter().collect();
    let b: RootSet = [id(2), id(9)].into_iter().collect();
    let c: RootSet = [id(3), id(4)].into_iter().collect();
    assert!(a.shares_root(&b) && b.shares_root(&a));
    assert!(!a.shares_root(&c) && !c.shares_root(&a));
    assert!(!a.shares_root(&RootSet::new()));
}

#[test]
fn a_set_does_not_depend_on_the_order_its_roots_arrive_in() {
    let forward: RootSet = [id(1), id(2), id(3), id(2)].into_iter().collect();
    let mut backward = RootSet::new();
    for n in [3, 2, 1, 1] {
        backward.insert(id(n));
    }
    assert_eq!(forward, backward);
    assert_eq!(forward.len(), 3);
}

#[test]
fn hex_ids_read_in_either_case_and_keep_their_length() {
    let lower = "0123456789abcdef0123456789abcdef01234567";
    let a = CommitId::parse_hex(lower).unwrap();
    assert_eq!(a, CommitId::parse_hex(&lower.to_uppercase()).unwrap());
    assert_eq!(a.to_string(), lower);
    let long = CommitId::parse_hex(&format!("{lower}{}", "0".repeat(24))).unwrap();
    assert_ne!(a, long);
    assert_eq!(CommitId::parse_hex(&lower[1..]), Err(CommitIdError::Length));
    assert_eq!(CommitId::parse_hex(&format!("g{}", &lower[1..])), Err(CommitIdError::Hex));
    assert_eq!(CommitId::from_bytes(&[0; 21]), Err(CommitIdError::Length));
}

#[test]
fn a_moved_tip_is_walked_from_the_recorded_one() {
    let mut record = RootRecord::new(id(10), [id(1)].into_iter().collect());
    assert_eq!(record.plan(&id(10), true), WalkPlan::Current);
    assert_eq!(record.plan(&id(11), true), WalkPlan::Since(id(10)));
    // A rewrite: the recorded tip is no longer in the new history.
    assert_eq!(record.plan(&id(11), false), WalkPlan::Full);

    // A merge of an unrelated history adds a root; the old one stays.
    record.advance(id(11), [id(2)]);
    assert_eq!(record.tip(), &id(11));
    assert!(record.roots().contains(&id(1)) && record.roots().contains(&id(2)));
}

/// One root, then a panic where the second would be.
#[cfg(test)]
fn interrupted_walk() -> impl Iterator<Item = CommitId> {
    [1, 2].into_iter().map(|n| if n == 2 { panic!("the walk stopped") } else { id(n) })
}

#[test]
fn a_walk_that_panics_leaves_a_set_as_it_was() {
    let before: RootSet = [id(3), id(5)].into_iter().collect();
    let mut set = before.clone();
    assert!(catch_unwind(AssertUnwindSafe(|| set.extend(interrupted_walk()))).is_err());
    assert_eq!(set, before);
}

#[test]
fn a_walk_that_panics_leaves_a_record_at_its_old_tip() {
    let before = RootRecord::new(id(10), [id(3)].into_iter().collect());
    let mut record = before.clone();
    assert!(catch_unwind(AssertUnwindSafe(|| record.advance(id(11), interrupted_walk()))).is_err());
    assert_eq!(record.plan(&id(11), true), WalkPlan::Since(id(10)));
    assert_eq!(record, before);
}
