//! Merging an item's versions: which versions stay current when devices write without seeing each
//! other, what each merge rule makes of them, and the versions a tracker refuses.

use craft_vault::{
    Basis, Class, Current, DecodeError, Entry, EntryDraft, EntryHash, Holder, ItemContext, ItemId, ItemKey, ItemVersions, Log, MAX_BASIS, MergeError,
    MergeRule, Opener, Resolved, VaultKey, VersionId, open_item, seal_under_vault_key, split_frame,
};

use crate::support::{Device, TestRng, VAULT, append, new_log, sign_next};

const ITEM: ItemId = ItemId([0x22; 16]);

/// A vault with devices `a` (the first), `b` and `c`.
struct Vault {
    a: Device,
    b: Device,
    c: Device,
    log: Log,
    entries: Vec<Entry>,
}

fn vault() -> Vault {
    let (a, b, c) = (Device::new(1), Device::new(2), Device::new(3));
    let (mut log, mut entries) = new_log(&a);
    for d in [&b, &c] {
        let add = sign_next(&log, &a, &d.add(0));
        append(&mut log, &mut entries, add);
    }
    Vault { a, b, c, log, entries }
}

fn device(v: &Vault, n: u8) -> &Device {
    match n {
        1 => &v.a,
        2 => &v.b,
        _ => &v.c,
    }
}

fn id(n: u8, counter: u64) -> VersionId {
    VersionId { device: Device::new(n).id, counter }
}

fn basis(list: &[(u8, u64)]) -> Basis {
    Basis::new(list.iter().map(|&(n, c)| id(n, c))).unwrap()
}

/// Appends a version of `item` by device `n` with `counter`, and returns its entry.
fn write_item(v: &mut Vault, item: ItemId, n: u8, counter: u64) -> Entry {
    let draft = EntryDraft::item(item, counter, EntryHash::ZERO, vec![n; 8], 0).unwrap();
    let entry = sign_next(&v.log, device(v, n), &draft);
    append(&mut v.log, &mut v.entries, entry.clone());
    entry
}

/// Appends a version of the test item by device `n` with `counter` and applies it with `replaces`.
fn write(v: &mut Vault, tracker: &mut ItemVersions, n: u8, counter: u64, replaces: &[(u8, u64)]) -> Entry {
    let entry = write_item(v, ITEM, n, counter);
    tracker.apply(&v.log, &entry, &basis(replaces)).unwrap();
    entry
}

fn ids(list: &[Current]) -> Vec<VersionId> {
    list.iter().map(|c| c.id).collect()
}

fn resolved_ids(r: Resolved) -> Vec<VersionId> {
    match r {
        Resolved::Empty => vec![],
        Resolved::One(c) => vec![c.id],
        Resolved::Conflict(list) | Resolved::Fields(list) => ids(&list),
    }
}

#[test]
fn a_concurrent_edit_stays_current_even_when_the_other_writer_moves_past_its_counter() {
    let mut v = vault();
    let mut t = ItemVersions::new(ITEM);
    write(&mut v, &mut t, 1, 1, &[]);
    // a and b both edit version (a, 1). b edits again before it sees a's edit, so its counter
    // passes a's without replacing it.
    write(&mut v, &mut t, 1, 2, &[(1, 1)]);
    write(&mut v, &mut t, 2, 2, &[(1, 1)]);
    write(&mut v, &mut t, 2, 3, &[(2, 2)]);
    assert!(t.in_conflict());
    assert!(matches!(t.resolve(MergeRule::KeepBoth), Resolved::Conflict(_)));
    assert_eq!(resolved_ids(t.resolve(MergeRule::KeepBoth)), vec![id(2, 3), id(1, 2)]);
    assert!(matches!(t.resolve(MergeRule::PerField), Resolved::Fields(_)));
    assert_eq!(resolved_ids(t.resolve(MergeRule::PerField)), vec![id(2, 3), id(1, 2)]);
    assert_eq!(t.resolve(MergeRule::LastWriter), Resolved::One(t.current()[0]));
    assert_eq!(t.current()[0].id, id(2, 3));
}

#[test]
fn a_version_that_replaces_every_current_version_ends_the_conflict() {
    let mut v = vault();
    let mut t = ItemVersions::new(ITEM);
    write(&mut v, &mut t, 1, 1, &[]);
    write(&mut v, &mut t, 2, 1, &[]);
    assert!(t.in_conflict());
    let pick = t.basis();
    let counter = t.next_counter(None).unwrap();
    assert!(counter > 1);
    let entry = write_item(&mut v, ITEM, 3, counter);
    t.apply(&v.log, &entry, &pick).unwrap();
    assert!(!t.in_conflict());
    assert_eq!(resolved_ids(t.resolve(MergeRule::KeepBoth)), vec![VersionId::of(&entry)]);
}

#[test]
fn a_write_after_a_queued_one_is_accepted_whichever_counter_is_higher() {
    // c queues a version while a's versions reach the log first, with counters below and above
    // the queued one.
    for others in [1u64, 3] {
        let mut v = vault();
        let mut t = ItemVersions::new(ITEM);
        let queued = 2;
        write(&mut v, &mut t, 1, 1, &[]);
        if others == 3 {
            write(&mut v, &mut t, 1, 2, &[]);
            write(&mut v, &mut t, 1, 3, &[]);
        }
        let next = t.next_counter(Some(queued)).unwrap();
        let replaces = t.basis();
        write(&mut v, &mut t, 3, queued, &[(1, 1)]);
        let entry = write_item(&mut v, ITEM, 3, next);
        assert_eq!(t.apply(&v.log, &entry, &replaces), Ok(()), "{others}");
        assert_eq!(resolved_ids(t.resolve(MergeRule::KeepBoth)), vec![id(3, next)], "{others}");
    }
}

#[test]
fn versions_this_device_cannot_open_still_count_toward_the_counter() {
    let mut v = vault();
    let mut t = ItemVersions::new(ITEM);
    // Versions written before a narrowing that this device can no longer open, then the first
    // version of the new generation, which names them.
    let before = [write_item(&mut v, ITEM, 1, 1), write_item(&mut v, ITEM, 2, 2)];
    let after = write_item(&mut v, ITEM, 1, 3);
    assert_eq!(t.clone().apply(&v.log, &after, &basis(&[(2, 2)])), Err(MergeError::CounterSkipsAhead));
    for entry in &before {
        t.apply_unread(&v.log, entry).unwrap();
    }
    assert_eq!(t.resolve(MergeRule::KeepBoth), Resolved::Empty);
    assert_eq!(t.apply_unread(&v.log, &before[1]), Err(MergeError::OutOfOrder));
    t.apply(&v.log, &after, &basis(&[(2, 2)])).unwrap();
    assert_eq!(resolved_ids(t.resolve(MergeRule::KeepBoth)), vec![id(1, 3)]);
    // An unread version replaces its writer's earlier version.
    let unread = write_item(&mut v, ITEM, 1, 4);
    t.apply_unread(&v.log, &unread).unwrap();
    assert_eq!(t.resolve(MergeRule::KeepBoth), Resolved::Empty);
    assert_eq!(t.next_counter(None), Ok(5));
}

#[test]
fn a_counter_tie_goes_to_the_lower_device_id_in_either_log_order() {
    for order in [[1u8, 2], [2, 1]] {
        let mut v = vault();
        let mut t = ItemVersions::new(ITEM);
        for n in order {
            write(&mut v, &mut t, n, 1, &[]);
        }
        assert_eq!(resolved_ids(t.resolve(MergeRule::LastWriter)), vec![id(1, 1)], "{order:?}");
    }
}

#[test]
fn a_writers_later_version_replaces_its_earlier_one_without_naming_it() {
    let mut v = vault();
    let mut t = ItemVersions::new(ITEM);
    write(&mut v, &mut t, 1, 1, &[]);
    write(&mut v, &mut t, 1, 2, &[]);
    assert_eq!(resolved_ids(t.resolve(MergeRule::KeepBoth)), vec![id(1, 2)]);
}

#[test]
fn naming_a_version_before_it_is_written_does_not_replace_it() {
    let mut v = vault();
    let mut t = ItemVersions::new(ITEM);
    write(&mut v, &mut t, 1, 1, &[]);
    // a names b's first version, which b has not written yet.
    write(&mut v, &mut t, 1, 2, &[(2, 1)]);
    write(&mut v, &mut t, 2, 1, &[]);
    assert!(t.in_conflict());
    assert!(ids(&t.current()).contains(&id(2, 1)));
}

#[test]
fn a_refused_version_changes_nothing() {
    let mut v = vault();
    let mut t = ItemVersions::new(ITEM);
    write(&mut v, &mut t, 1, 1, &[]);
    write(&mut v, &mut t, 2, 2, &[(1, 1)]);
    let held = write_item(&mut v, ITEM, 3, 3);

    let other_item = write_item(&mut v, ItemId([0x33; 16]), 3, 3);
    let repeated = write_item(&mut v, ITEM, 2, 2);
    let zero = write_item(&mut v, ITEM, 3, 0);
    let skips = write_item(&mut v, ITEM, 3, 4);
    let not_after = write_item(&mut v, ITEM, 3, 3);
    let device_add = v.entries[1].clone();
    let mut other_log = vault();
    let elsewhere = write_item(&mut other_log, ITEM, 3, 3);
    let cases = [
        ("another item", &other_item, basis(&[]), MergeError::OtherItem),
        ("a device add", &device_add, basis(&[]), MergeError::NotAnItem),
        ("not in this log", &elsewhere, basis(&[]), MergeError::NotInLog),
        ("the same device's counter again", &repeated, basis(&[]), MergeError::CounterNotIncreasing),
        ("a zero counter", &zero, basis(&[]), MergeError::CounterNotIncreasing),
        ("a counter past every version", &skips, basis(&[]), MergeError::CounterSkipsAhead),
        ("a counter not after its basis", &not_after, basis(&[(2, 3)]), MergeError::CounterNotAfterBasis),
    ];
    for (name, entry, replaces, error) in cases {
        let before = t.clone();
        assert_eq!(t.apply(&v.log, entry, &replaces), Err(error), "{name}");
        assert_eq!(t, before, "{name}");
    }

    let after = write_item(&mut v, ITEM, 1, 3);
    t.apply(&v.log, &after, &basis(&[(2, 2)])).unwrap();
    let before = t.clone();
    assert_eq!(t.apply(&v.log, &held, &basis(&[])), Err(MergeError::OutOfOrder));
    assert_eq!(t, before);
}

#[test]
fn a_basis_names_at_most_max_basis_versions() {
    let full = (0..MAX_BASIS as u64).map(|c| id(1, c));
    assert!(Basis::new(full).is_ok());
    let over = (0..=MAX_BASIS as u64).map(|c| id(1, c));
    assert_eq!(Basis::new(over), Err(MergeError::TooManyReplaced(MAX_BASIS + 1)));
}

#[test]
fn a_basis_frame_reads_back_and_refuses_other_forms() {
    let b = basis(&[(2, 7), (1, 9)]);
    let framed = b.frame(b"content");
    let (read, content) = split_frame(&framed).unwrap();
    assert_eq!(read, b);
    assert_eq!(content, b"content");

    let mut version = framed.to_vec();
    version[1] ^= 1;
    assert!(matches!(split_frame(&version), Err(DecodeError::UnsupportedVersion(_))));
    let mut too_many = framed.to_vec();
    too_many[2] = MAX_BASIS as u8 + 1;
    assert_eq!(split_frame(&too_many).map(|_| ()), Err(DecodeError::Malformed("basis")));
    // The two versions swapped, then the first repeated.
    let mut swapped = framed[..3].to_vec();
    swapped.extend_from_slice(&framed[3 + 24..3 + 48]);
    swapped.extend_from_slice(&framed[3..3 + 24]);
    assert_eq!(split_frame(&swapped).map(|_| ()), Err(DecodeError::Malformed("basis")));
    let mut repeated = framed[..3 + 24].to_vec();
    repeated.extend_from_slice(&framed[3..3 + 24]);
    assert_eq!(split_frame(&repeated).map(|_| ()), Err(DecodeError::Malformed("basis")));
    assert_eq!(split_frame(&framed[..3 + 30]).map(|_| ()), Err(DecodeError::Truncated));
}

#[test]
fn a_sealed_version_carries_its_basis_to_the_device_that_opens_it() {
    let mut v = vault();
    let vault_key = VaultKey::from_bytes(&[9; 32]);
    let mut rng = TestRng::new(7);
    let mut t = ItemVersions::new(ITEM);
    for (n, counter, replaces) in [(1u8, 1u64, vec![]), (2, 2, vec![(1u8, 1u64)])] {
        let key = ItemKey::generate(&mut rng);
        let context = ItemContext { vault: VAULT, item: ITEM, counter };
        let content = basis(&replaces).frame(&[n; 4]);
        let body = seal_under_vault_key(&mut rng, &vault_key, &context, Class::Settings, 0, &key, &content).unwrap();
        let entry = sign_next(&v.log, device(&v, n), &EntryDraft::item(ITEM, counter, EntryHash::ZERO, body, 0).unwrap());
        append(&mut v.log, &mut v.entries, entry.clone());
        let opener = Opener { log: &v.log, holder: Holder::Device(v.c.id, &v.c.wrap), vault_key: Some(&vault_key), min_epoch: 0 };
        let opened = open_item(&opener, &entry, &[]).unwrap();
        let (read, rest) = split_frame(&opened.plaintext).unwrap();
        assert_eq!(rest, [n; 4]);
        t.apply(&v.log, &entry, &read).unwrap();
    }
    assert_eq!(resolved_ids(t.resolve(MergeRule::KeepBoth)), vec![id(2, 2)]);
}
