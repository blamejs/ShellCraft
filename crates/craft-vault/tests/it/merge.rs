//! Merging an item's versions: which versions stay current when devices write without seeing each
//! other, what each merge rule makes of them, the versions a tracker refuses, and the basis in a
//! sealed body's header.

use std::collections::{BTreeMap, BTreeSet};

use craft_vault::{
    Basis, Class, Current, DecodeError, Entry, EntryDraft, EntryHash, Holder, ItemContext, ItemError, ItemId, ItemKey, ItemVersions, Log, MAX_BASIS,
    MergeError, MergeRule, Opener, Resolved, Scope, Stamped, VaultKey, VersionId, WrapSecretKey, Writer, merge_fields, open_item, read_item_header,
    seal_under_vault_key, seal_wrapped, wrap_set_hash, wrap_to_scope,
};

use crate::support::{Device, TestRng, VAULT, append, new_log, sign_next};

const ITEM: ItemId = ItemId([0x22; 16]);

/// A vault with devices `a` (the first), `b` and `c`, a recovery key, the vault key and a
/// generator for the keys and nonces of the items the tests seal.
struct Vault {
    a: Device,
    b: Device,
    c: Device,
    log: Log,
    entries: Vec<Entry>,
    vault_key: VaultKey,
    rng: TestRng,
}

fn vault() -> Vault {
    let (a, b, c) = (Device::new(1), Device::new(2), Device::new(3));
    let (mut log, mut entries) = new_log(&a);
    let recovery = WrapSecretKey::from_seed(&[0xEE; 32]);
    let set = sign_next(&log, &a, &EntryDraft::recovery_key(recovery.public_key(), 0));
    append(&mut log, &mut entries, set);
    for d in [&b, &c] {
        let add = sign_next(&log, &a, &d.add(0));
        append(&mut log, &mut entries, add);
    }
    Vault { a, b, c, log, entries, vault_key: VaultKey::from_bytes(&[9; 32]), rng: TestRng::new(7) }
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

/// The versions a tracker's basis names, as (device number, counter) pairs.
fn named(t: &ItemVersions) -> Vec<(u8, u64)> {
    t.basis().versions().map(|v| (v.device.0[0], v.counter)).collect()
}

/// Signs `body` as a version of `item` by device `n` with `counter`, and appends it.
fn append_body(v: &mut Vault, item: ItemId, n: u8, counter: u64, body: Vec<u8>, wrap_set: EntryHash) -> Entry {
    let entry = sign_next(&v.log, device(v, n), &EntryDraft::item(item, counter, wrap_set, body, 0).unwrap());
    append(&mut v.log, &mut v.entries, entry.clone());
    entry
}

/// Seals a version of `item` by device `n` with `counter` under the vault key, naming `replaces`
/// as its basis, and appends it.
fn write_item(v: &mut Vault, item: ItemId, n: u8, counter: u64, replaces: &[(u8, u64)]) -> Entry {
    let key = ItemKey::generate(&mut v.rng);
    let context = ItemContext { vault: VAULT, item, writer: Device::new(n).id, counter, basis: basis(replaces) };
    let body = seal_under_vault_key(&mut v.rng, &v.vault_key, &context, Class::Settings, 0, &key, &[n; 8]).unwrap();
    append_body(v, item, n, counter, body, EntryHash::ZERO)
}

/// Writes a version of the test item and applies it.
fn write(v: &mut Vault, tracker: &mut ItemVersions, n: u8, counter: u64, replaces: &[(u8, u64)]) -> Entry {
    let entry = write_item(v, ITEM, n, counter, replaces);
    tracker.apply(&v.log, &entry).unwrap();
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
    let pick = named(&t);
    let counter = t.next_counter(None).unwrap();
    assert!(counter > 1);
    let entry = write(&mut v, &mut t, 3, counter, &pick);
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
        let replaces = named(&t);
        write(&mut v, &mut t, 3, queued, &[(1, 1)]);
        let entry = write_item(&mut v, ITEM, 3, next, &replaces);
        assert_eq!(t.apply(&v.log, &entry), Ok(()), "{others}");
        assert_eq!(resolved_ids(t.resolve(MergeRule::KeepBoth)), vec![id(3, next)], "{others}");
    }
}

#[test]
fn a_device_that_cannot_open_a_version_keeps_the_same_current_versions() {
    let mut v = vault();
    let mut t = ItemVersions::new(ITEM);
    write(&mut v, &mut t, 1, 1, &[]);
    write(&mut v, &mut t, 2, 1, &[]);
    assert!(t.in_conflict());
    // a narrows the item to itself and replaces both versions; c is left out.
    let narrow = Scope::Devices(BTreeSet::from([v.a.id]));
    let key = ItemKey::generate(&mut v.rng);
    let context = ItemContext { vault: VAULT, item: ITEM, writer: v.a.id, counter: 2, basis: basis(&[(1, 1), (2, 1)]) };
    let body = seal_wrapped(&mut v.rng, &context, Class::Settings, 1, &narrow, &key, b"narrowed").unwrap();
    let writer = Writer { log: &v.log, device: v.a.id, signing_key: &v.a.key, epoch: 0 };
    let wraps = wrap_to_scope(&mut v.rng, &writer, ITEM, 1, &narrow, &key).unwrap();
    let narrowed = append_body(&mut v, ITEM, 1, 2, body, wrap_set_hash(&wraps));
    let opener = Opener { log: &v.log, holder: Holder::Device(v.c.id, &v.c.wrap), vault_key: Some(&v.vault_key), min_epoch: 0 };
    assert_eq!(open_item(&opener, &narrowed, &wraps).unwrap_err(), ItemError::NotARecipient);
    // c reads the basis without opening the version, so the replaced versions leave its view too.
    assert_eq!(read_item_header(narrowed.body()).unwrap().basis, basis(&[(1, 1), (2, 1)]));
    t.apply(&v.log, &narrowed).unwrap();
    assert_eq!(resolved_ids(t.resolve(MergeRule::KeepBoth)), vec![id(1, 2)]);
    // The scope is widened again with a version that names only the narrowed one.
    write(&mut v, &mut t, 1, 3, &[(1, 2)]);
    assert!(!t.in_conflict());
    assert_eq!(resolved_ids(t.resolve(MergeRule::KeepBoth)), vec![id(1, 3)]);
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
    let held = write_item(&mut v, ITEM, 3, 3, &[]);

    let other_item = write_item(&mut v, ItemId([0x33; 16]), 3, 3, &[]);
    let repeated = write_item(&mut v, ITEM, 2, 2, &[]);
    let zero = write_item(&mut v, ITEM, 3, 0, &[]);
    let skips = write_item(&mut v, ITEM, 3, 4, &[]);
    let not_after = write_item(&mut v, ITEM, 3, 3, &[(2, 3)]);
    let unsealed = append_body(&mut v, ITEM, 3, 3, vec![3; 8], EntryHash::ZERO);
    let device_add = v.entries[2].clone();
    let mut other_log = vault();
    let elsewhere = write_item(&mut other_log, ITEM, 3, 3, &[]);
    let cases = [
        ("another item", &other_item, MergeError::OtherItem),
        ("a device add", &device_add, MergeError::NotAnItem),
        ("not in this log", &elsewhere, MergeError::NotInLog),
        ("a body that is not a sealed item", &unsealed, MergeError::Body(DecodeError::UnsupportedVersion(0x0303))),
        ("the same device's counter again", &repeated, MergeError::CounterNotIncreasing),
        ("a zero counter", &zero, MergeError::CounterNotIncreasing),
        ("a counter past every version", &skips, MergeError::CounterSkipsAhead),
        ("a counter not after its basis", &not_after, MergeError::CounterNotAfterBasis),
    ];
    for (name, entry, error) in cases {
        let before = t.clone();
        assert_eq!(t.apply(&v.log, entry), Err(error), "{name}");
        assert_eq!(t, before, "{name}");
    }

    let after = write_item(&mut v, ITEM, 1, 3, &[(2, 2)]);
    t.apply(&v.log, &after).unwrap();
    let before = t.clone();
    assert_eq!(t.apply(&v.log, &held), Err(MergeError::OutOfOrder));
    assert_eq!(t, before);
}

#[test]
fn a_tracker_refuses_versions_from_a_log_that_does_not_hold_the_last_one_it_applied() {
    let (mut v, mut fork) = (vault(), vault());
    let mut t = ItemVersions::new(ITEM);
    write(&mut v, &mut t, 1, 1, &[]);
    // The fork holds another version at the sequence of the applied one, then a version whose
    // sequence, counter and basis would all pass.
    write_item(&mut fork, ITEM, 2, 1, &[]);
    let next = write_item(&mut fork, ITEM, 2, 2, &[(1, 1)]);
    let before = t.clone();
    assert_eq!(t.apply(&fork.log, &next), Err(MergeError::OtherLog));
    assert_eq!(t, before);
    write(&mut v, &mut t, 2, 2, &[(1, 1)]);
    assert_eq!(resolved_ids(t.resolve(MergeRule::KeepBoth)), vec![id(2, 2)]);
}

#[test]
fn a_basis_names_at_most_max_basis_versions() {
    let full = (0..MAX_BASIS as u64).map(|c| id(1, c));
    assert!(Basis::new(full).is_ok());
    let over = (0..=MAX_BASIS as u64).map(|c| id(1, c));
    assert_eq!(Basis::new(over), Err(MergeError::TooManyReplaced(MAX_BASIS + 1)));
}

#[test]
fn the_basis_in_a_sealed_header_reads_back_and_refuses_other_forms() {
    let mut v = vault();
    let key = ItemKey::generate(&mut v.rng);
    let b = basis(&[(2, 7), (1, 9)]);
    let context = ItemContext { vault: VAULT, item: ITEM, writer: v.a.id, counter: 10, basis: b.clone() };
    let body = seal_under_vault_key(&mut v.rng, &v.vault_key, &context, Class::Settings, 0, &key, b"content").unwrap();
    assert_eq!(read_item_header(&body).unwrap().basis, b);

    // The basis starts after the format version, class, protection, generation and the scope
    // `AllDevices`.
    let at = 2 + 1 + 1 + 4 + 2;
    let read = |bytes: &[u8]| read_item_header(bytes).map(|h| h.basis);
    // `count` versions in ascending order, then the sealed item key, a nonce and a tag.
    let naming = |count: u8| {
        let mut bytes = body[..at].to_vec();
        bytes.push(count);
        for n in 1..=count {
            bytes.extend_from_slice(&[n; 16]);
            bytes.extend_from_slice(&1u64.to_be_bytes());
        }
        bytes.extend_from_slice(&[0; 24 + 32 + 16 + 24 + 16]);
        bytes
    };
    assert_eq!(read(&naming(MAX_BASIS as u8)).map(|b| b.versions().count()), Ok(MAX_BASIS));
    assert_eq!(read(&naming(MAX_BASIS as u8 + 1)), Err(DecodeError::Malformed("basis")));
    // The two versions swapped, then the first repeated.
    let (first, second) = (at + 1..at + 1 + 24, at + 1 + 24..at + 1 + 48);
    let mut swapped = body.clone();
    swapped[first.clone()].copy_from_slice(&body[second.clone()]);
    swapped[second.clone()].copy_from_slice(&body[first.clone()]);
    assert_eq!(read(&swapped), Err(DecodeError::Malformed("basis")));
    let mut repeated = body.clone();
    repeated[second].copy_from_slice(&body[first]);
    assert_eq!(read(&repeated), Err(DecodeError::Malformed("basis")));
    assert_eq!(read(&body[..at + 1 + 30]), Err(DecodeError::Truncated));
}

#[test]
fn a_changed_basis_does_not_open() {
    let mut v = vault();
    let key = ItemKey::generate(&mut v.rng);
    let context = ItemContext { vault: VAULT, item: ITEM, writer: v.a.id, counter: 2, basis: basis(&[(2, 1)]) };
    let body = seal_under_vault_key(&mut v.rng, &v.vault_key, &context, Class::Settings, 0, &key, b"content").unwrap();
    // The last byte of the named version's counter, 1 made 0.
    let mut changed = body.clone();
    changed[2 + 1 + 1 + 4 + 2 + 1 + 16 + 7] = 0;
    assert_eq!(read_item_header(&changed).unwrap().basis, basis(&[(2, 0)]));
    let held = append_body(&mut v, ITEM, 1, 2, body, EntryHash::ZERO);
    let entry = append_body(&mut v, ITEM, 1, 2, changed, EntryHash::ZERO);
    let opener = Opener { log: &v.log, holder: Holder::Device(v.a.id, &v.a.wrap), vault_key: Some(&v.vault_key), min_epoch: 0 };
    assert_eq!(&open_item(&opener, &held, &[]).unwrap().plaintext[..], b"content");
    assert_eq!(open_item(&opener, &entry, &[]).unwrap_err(), ItemError::Open);
}

fn fields(list: &[(&'static str, u64, u32)]) -> BTreeMap<&'static str, Stamped<u32>> {
    list.iter().map(|&(name, stamp, value)| (name, Stamped { stamp, value })).collect()
}

#[test]
fn each_field_takes_the_value_with_the_latest_stamp() {
    let first = fields(&[("limit", 5, 1), ("reset", 9, 1), ("ended", 3, 1)]);
    let second = fields(&[("limit", 7, 2), ("reset", 4, 2), ("window", 1, 2)]);
    let merged = fields(&[("limit", 7, 2), ("reset", 9, 1), ("ended", 3, 1), ("window", 1, 2)]);
    assert_eq!(merge_fields(&[first.clone(), second.clone()]), merged);
    assert_eq!(merge_fields(&[second, first]), merged);
    assert!(merge_fields::<&str, u32>(&[]).is_empty());
}

#[test]
fn a_stamp_tie_goes_to_the_version_listed_first() {
    let first = fields(&[("limit", 5, 1)]);
    let second = fields(&[("limit", 5, 2)]);
    assert_eq!(merge_fields(&[first.clone(), second.clone()]), first);
    assert_eq!(merge_fields(&[second.clone(), first]), second);
}
