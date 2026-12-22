use craft_layered_file::{
    Assessment, Choice, Conflict, ConflictKind, ContentHash, DamageKind, Expect, MINE_MARK, Resolution, ResolveError, Scope, THEIRS_MARK, assess,
    compose,
};

use crate::{device, md};

#[cfg(test)]
fn review(a: Assessment) -> Conflict {
    match a {
        Assessment::Review(c) => c,
        other => panic!("not a review: {other:?}"),
    }
}

#[test]
fn the_file_and_the_item_against_the_last_write_give_the_state() {
    assert_eq!(assess("v1", Some("v1"), "v1", None), Assessment::Clean);
    assert_eq!(assess("v1", Some("v1"), "v2", None), Assessment::Incoming);
    assert_eq!(assess("v1", Some("v2"), "v2", None), Assessment::Converged);
    assert_eq!(review(assess("v1", Some("v2"), "v1", None)).kind(), ConflictKind::LocalEdit);
    assert_eq!(review(assess("v1", Some("v2"), "v3", None)).kind(), ConflictKind::Both);
    assert_eq!(review(assess("v1", None, "v1", None)).kind(), ConflictKind::Missing);
    assert_eq!(review(assess("v1", None, "v2", None)).kind(), ConflictKind::Missing);
}

#[test]
fn each_choice_says_what_to_write() {
    let (m, me) = (md(), device("me"));
    let c = review(assess("a\n", Some("mine\n"), "theirs\n", Some(device("other"))));
    let resolve = |choice| c.resolve(choice, Scope::Synced, &me, &m);
    assert_eq!(resolve(Choice::KeepMine), Ok(Resolution::Adopt("mine\n".into())));
    assert_eq!(resolve(Choice::TakeTheirs), Ok(Resolution::Write("theirs\n".into())));
    assert_eq!(resolve(Choice::Merge("both\n".into())), Ok(Resolution::Write("both\n".into())));
    assert_eq!(
        resolve(Choice::KeepBoth),
        Ok(Resolution::Sections { base: String::new(), mine: (device("me"), "mine\n".into()), theirs: (device("other"), "theirs\n".into()) })
    );
    assert_eq!(c.expect(), Expect::Hash(ContentHash::of(b"mine\n")));
}

#[test]
fn shared_base_files_resolve_with_their_markers_and_keep_both_drops_them() {
    let (m, me) = (md(), device("me"));
    let file = |base: &str, section: &str| compose(Scope::SharedBase, base, section, &me, &m).unwrap();
    let (last, mine, theirs) = (file("base\n", "s\n"), file("base\n", "mine\n"), file("theirs\n", "s\n"));
    let c = review(assess(&last, Some(&mine), &theirs, Some(device("other"))));
    let resolve = |choice| c.resolve(choice, Scope::SharedBase, &me, &m);
    assert_eq!(resolve(Choice::KeepMine), Ok(Resolution::Adopt(mine.clone())));
    assert_eq!(resolve(Choice::TakeTheirs), Ok(Resolution::Write(theirs.clone())));
    let Ok(Resolution::Sections { mine: (_, mine_body), theirs: (_, theirs_body), .. }) = resolve(Choice::KeepBoth) else { panic!("not sections") };
    assert_eq!((mine_body.as_str(), theirs_body.as_str()), ("base\nmine\n", "theirs\ns\n"));
    // A merged text that names another device's section is damaged.
    let other = file("x\n", "y\n").replace("me ", "other ");
    assert!(matches!(resolve(Choice::Merge(other)), Err(ResolveError::Damaged(ref d)) if matches!(d.kind, DamageKind::OtherDevice(_))));
}

#[test]
fn no_choice_writes_over_a_damaged_file() {
    let (m, me) = (md(), device("me"));
    let written = compose(Scope::SharedBase, "base\n", "s\n", &me, &m).unwrap();
    let damaged = written.replace(&format!("{}\n", m.end(&me)), "");
    let c = review(assess(&written, Some(&damaged), &written, Some(device("other"))));
    for choice in [Choice::KeepMine, Choice::TakeTheirs, Choice::Merge(written.clone()), Choice::KeepBoth] {
        let refused = c.resolve(choice.clone(), Scope::SharedBase, &me, &m);
        assert!(
            matches!(refused, Err(ResolveError::FileDamaged(ref d)) if d.kind == DamageKind::BeginWithoutEnd && d.line == 2),
            "{choice:?}: {refused:?}"
        );
    }
}

#[test]
fn a_deleted_file_is_kept_deleted_or_written_again_only_by_choice() {
    let (m, me) = (md(), device("me"));
    let c = review(assess("a\n", None, "a\n", None));
    let resolve = |choice| c.resolve(choice, Scope::Synced, &me, &m);
    assert_eq!(resolve(Choice::KeepMine), Ok(Resolution::Unmanage));
    assert_eq!(resolve(Choice::TakeTheirs), Ok(Resolution::Write("a\n".into())));
    assert_eq!(resolve(Choice::KeepBoth), Err(ResolveError::FileMissing));
    assert_eq!(c.expect(), Expect::Absent);
}

#[test]
fn keeping_both_needs_a_change_from_another_device() {
    let (m, me) = (md(), device("me"));
    let local = review(assess("a\n", Some("b\n"), "a\n", None));
    assert_eq!(local.resolve(Choice::KeepBoth, Scope::Synced, &me, &m), Err(ResolveError::NeedsTwoDevices));
    let own = review(assess("a\n", Some("b\n"), "c\n", Some(device("me"))));
    assert_eq!(own.resolve(Choice::KeepBoth, Scope::Synced, &me, &m), Err(ResolveError::NeedsTwoDevices));
}

#[test]
fn keeping_both_refuses_a_text_too_large_to_hold_its_markers() {
    let (m, me) = (md(), device("me"));
    let full = "x".repeat(craft_layered_file::MAX_FILE_BYTES - 1) + "\n";
    let c = review(assess("a\n", Some(&full), "b\n", Some(device("other"))));
    assert_eq!(c.resolve(Choice::KeepBoth, Scope::Synced, &me, &m), Err(ResolveError::TooLarge));
    assert_eq!(c.resolve(Choice::KeepMine, Scope::Synced, &me, &m), Ok(Resolution::Adopt(full.clone())));
}

#[test]
fn a_merge_with_conflict_marks_or_marker_lines_left_in_it_is_refused() {
    let (m, me) = (md(), device("me"));
    let c = review(assess("a\n", Some("m\n"), "t\n", Some(device("other"))));
    let resolve = |choice| c.resolve(choice, Scope::Synced, &me, &m);
    let draft = c.merge_draft().unwrap();
    assert_eq!(draft.conflicts, 1);
    assert!(draft.text.contains(MINE_MARK));
    assert_eq!(resolve(Choice::Merge(draft.text)), Err(ResolveError::UnresolvedConflict { line: 1 }));
    let marker = format!("x\n{}\n", m.end(&me));
    assert!(matches!(resolve(Choice::Merge(marker)), Err(ResolveError::Damaged(ref d)) if d.line == 2));
    // A setext heading underline is not a conflict mark.
    assert!(resolve(Choice::Merge("Title\n=======\n".into())).is_ok());
    // Marks that an editor left trailing white space on are still marks.
    let spaced = format!("ok\n{MINE_MARK} \r\nm\n=======\nt\n{THEIRS_MARK}\t\n");
    assert_eq!(resolve(Choice::Merge(spaced)), Err(ResolveError::UnresolvedConflict { line: 2 }));
    let theirs_only = format!("ok\n{THEIRS_MARK}  \n");
    assert_eq!(resolve(Choice::Merge(theirs_only)), Err(ResolveError::UnresolvedConflict { line: 2 }));
}

#[test]
fn a_byte_order_mark_does_not_hide_a_conflict_mark() {
    let (m, me) = (md(), device("me"));
    let c = review(assess("a\n", Some("m\n"), "t\n", Some(device("other"))));
    let merged = format!("\u{feff}{MINE_MARK}\nm\n");
    assert_eq!(c.resolve(Choice::Merge(merged), Scope::Synced, &me, &m), Err(ResolveError::UnresolvedConflict { line: 1 }));
}

#[test]
fn keeping_both_puts_a_byte_order_mark_in_the_base() {
    let (m, me) = (md(), device("me"));
    let c = review(assess("a\n", Some("\u{feff}mine\n"), "theirs\n", Some(device("other"))));
    let Ok(Resolution::Sections { base, mine: (_, mine), theirs: (_, theirs) }) = c.resolve(Choice::KeepBoth, Scope::Synced, &me, &m) else {
        panic!("not sections")
    };
    assert_eq!((base.as_str(), mine.as_str(), theirs.as_str()), ("\u{feff}", "mine\n", "theirs\n"));
    let file = compose(Scope::SharedBase, &base, &mine, &me, &m).unwrap();
    assert!(file.starts_with(&format!("\u{feff}{}\nmine\n", m.begin(&me))), "{file:?}");
}

#[test]
fn the_conflict_diff_compares_both_sides_with_the_last_write() {
    let c = review(assess("a\nb\nc\n", Some("A\nb\nc\n"), "a\nb\nC\n", Some(device("other"))));
    let hunks = c.diff().unwrap();
    assert_eq!(crate::diff3::side(&hunks, true), "A\nb\nc\n");
    assert_eq!(crate::diff3::side(&hunks, false), "a\nb\nC\n");
}
