//! Checkpoints, deletes and tombstones: a new device that starts from a checkpoint two devices
//! signed, the checks on the checkpoint's signatures and key entries, a device behind a delete
//! that takes tombstones for the removed versions, and the trackers that continue from a
//! checkpoint.

use craft_vault::{
    Accepted, Basis, CHECKPOINT_SIGNATURE_LEN, Checkpoint, CheckpointError, CheckpointSignature, Class, Comparison, DecodeError, DeviceId, Entry,
    EntryDraft, EntryHash, EntryKind, FRESH_HEAD_MS, HeadBook, Holder, ItemContext, ItemId, ItemKey, ItemVersions, Log, LogError, MAX_BODY,
    MAX_DEVICES, MergeError, Opener, Position, SignedHead, TOMBSTONE_LEN, Tombstone, VaultKey, VersionId, ViewCheck, WrapSecretKey, check_wraps,
    open_item, seal_under_vault_key,
};

use crate::support::{Device, TestRng, VAULT, append, new_log, sign_next};

const X: ItemId = ItemId([0x0A; 16]);
const Y: ItemId = ItemId([0x0B; 16]);
const Z: ItemId = ItemId([0x0C; 16]);

/// A vault with devices `a` (the first), `b` and `c` and a recovery key, and the entries of three
/// items: X with two versions in conflict, Y with a version that a delete removed and the version
/// that replaced it, and Z, which a delete removed entirely.
struct Scene {
    a: Device,
    b: Device,
    c: Device,
    log: Log,
    entries: Vec<Entry>,
    vault_key: VaultKey,
    rng: TestRng,
}

impl Scene {
    fn device(&self, n: u8) -> &Device {
        match n {
            1 => &self.a,
            2 => &self.b,
            _ => &self.c,
        }
    }

    /// Seals a version of `item` by device `n` with `counter`, naming `replaces`, and appends it.
    fn write(&mut self, item: ItemId, n: u8, counter: u64, replaces: &[(u8, u64)]) -> Entry {
        let key = ItemKey::generate(&mut self.rng);
        let basis = Basis::new(replaces.iter().map(|&(d, c)| id(d, c))).unwrap();
        let context = ItemContext { vault: VAULT, item, counter, basis };
        let body = seal_under_vault_key(&mut self.rng, &self.vault_key, &context, Class::Settings, 0, &key, &[n; 8]).unwrap();
        let entry = sign_next(&self.log, self.device(n), &EntryDraft::item(item, counter, EntryHash::ZERO, body, 0).unwrap());
        append(&mut self.log, &mut self.entries, entry.clone());
        entry
    }

    /// Appends device `n`'s delete of `item`'s versions below `below`.
    fn delete(&mut self, item: ItemId, n: u8, below: u64) -> Entry {
        let entry = sign_next(&self.log, self.device(n), &EntryDraft::delete(item, below, 0));
        append(&mut self.log, &mut self.entries, entry.clone());
        entry
    }

    /// Every entry of `item`, applied in log order to a new tracker over `log`.
    fn track(&self, log: &Log, item: ItemId) -> ItemVersions {
        let mut tracker = ItemVersions::new(item);
        for entry in self.entries.iter().filter(|e| e.header().item == item && e.header().kind != EntryKind::DeviceAdd) {
            tracker.apply(log, entry).unwrap();
        }
        tracker
    }

    /// The checkpoint at the log's head, built from the log and the trackers of X, Y and Z.
    fn checkpoint(&self) -> Checkpoint {
        let trackers = [self.track(&self.log, X), self.track(&self.log, Y), self.track(&self.log, Z)];
        Checkpoint::build(&self.log, &trackers).unwrap()
    }
}

fn id(n: u8, counter: u64) -> VersionId {
    VersionId { device: Device::new(n).id, counter }
}

/// Sequences: 0 adds a, 1 sets the recovery key, 2 and 3 add b and c. X: (a, 1) at 4, then (b, 2)
/// at 5 and (c, 2) at 6, both replacing it. Y: (a, 1) at 7, (a, 2) at 8, and a delete below 8 at
/// 9. Z: (b, 1) at 10 and a delete below 11 at 11.
fn scene() -> Scene {
    let (a, b, c) = (Device::new(1), Device::new(2), Device::new(3));
    let (mut log, mut entries) = new_log(&a);
    let recovery = WrapSecretKey::from_seed(&[0xEE; 32]);
    let set = sign_next(&log, &a, &EntryDraft::recovery_key(recovery.public_key(), 0));
    append(&mut log, &mut entries, set);
    for d in [&b, &c] {
        let add = sign_next(&log, &a, &d.add(0));
        append(&mut log, &mut entries, add);
    }
    let mut s = Scene { a, b, c, log, entries, vault_key: VaultKey::from_bytes(&[9; 32]), rng: TestRng::new(11) };
    s.write(X, 1, 1, &[]);
    s.write(X, 2, 2, &[(1, 1)]);
    s.write(X, 3, 2, &[(1, 1)]);
    s.write(Y, 1, 1, &[]);
    s.write(Y, 1, 2, &[(1, 1)]);
    s.delete(Y, 1, 8);
    s.write(Z, 2, 1, &[]);
    s.delete(Z, 2, 11);
    s
}

/// `entries` accepted into a new log of the vault.
fn replay(s: &Scene, entries: &[Entry]) -> Log {
    let mut log = Log::new(VAULT, s.a.id, s.a.key.verifying_key());
    for entry in entries {
        log.accept(entry).unwrap();
    }
    log
}

fn current_ids(t: &ItemVersions) -> Vec<VersionId> {
    t.current().iter().map(|c| c.id).collect()
}

#[test]
fn a_new_device_starts_from_a_checkpoint_two_devices_signed_and_keeps_the_same_versions() {
    let mut s = scene();
    let by_a = s.checkpoint();
    // b builds the checkpoint from its own copy of the log, and signs it only when it is the same.
    let b_log = replay(&s, &s.entries);
    let by_b = Checkpoint::build(&b_log, &[s.track(&b_log, Z), s.track(&b_log, X), s.track(&b_log, Y)]).unwrap();
    assert_eq!(by_b.to_bytes(), by_a.to_bytes());
    let signatures = [by_a.sign(s.a.id, &s.a.key), by_b.sign(s.b.id, &s.b.key)];

    let read = Checkpoint::from_bytes(&by_a.to_bytes()).unwrap();
    let verified = read.verify(s.a.id, &s.a.key.verifying_key(), &signatures).unwrap();
    assert_eq!(verified.signers().collect::<Vec<_>>(), vec![s.a.id, s.b.id]);
    let mut new_log = Log::from_checkpoint(&verified);
    assert_eq!(new_log.head(), s.log.head());
    assert_eq!(new_log.devices().collect::<Vec<_>>(), s.log.devices().collect::<Vec<_>>());
    assert_eq!(new_log.recovery_key(), s.log.recovery_key());

    let mut trackers: Vec<ItemVersions> = [X, Y, Z].iter().map(|&item| ItemVersions::from_checkpoint(&verified, &new_log, item).unwrap()).collect();
    // Y's first version is gone, and Z has no version.
    assert_eq!(current_ids(&trackers[1]), vec![id(1, 2)]);
    assert!(trackers[2].current().is_empty());

    // Writes after the checkpoint apply the same way on the new device and on one with the whole
    // log, including the conflict on X, which the checkpoint carried, and a new version of Z,
    // whose counter must still pass the deleted one's.
    let after = [s.write(X, 1, 3, &[(2, 2)]), s.write(Z, 2, 2, &[]), s.write(Y, 3, 3, &[(1, 2)])];
    for entry in &after {
        new_log.accept(entry).unwrap();
        let tracker = trackers.iter_mut().find(|t| t.item() == entry.header().item).unwrap();
        tracker.apply(&new_log, entry).unwrap();
    }
    for t in &trackers {
        let full = s.track(&s.log, t.item());
        assert_eq!(t.current(), full.current(), "{:?}", t.item());
        assert_eq!(t.next_counter(None), full.next_counter(None));
    }
    assert_eq!(current_ids(&trackers[0]), vec![id(1, 3), id(3, 2)]);
    // A later checkpoint built on the new device is the one a device with the whole log builds.
    assert_eq!(Checkpoint::build(&new_log, &trackers).unwrap(), s.checkpoint());
}

#[test]
fn a_device_started_from_a_checkpoint_opens_current_versions_before_its_head() {
    let s = scene();
    let cp = Checkpoint::from_bytes(&s.checkpoint().to_bytes()).unwrap();
    let verified = cp.verify(s.a.id, &s.a.key.verifying_key(), &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]).unwrap();
    let mut log = Log::from_checkpoint(&verified);
    for sequence in [5, 6, 8] {
        let entry = &s.entries[sequence];
        assert_eq!(log.accept(entry), Ok(Accepted::AlreadyHeld));
        check_wraps(&log, entry, &[]).unwrap();
        let opener = Opener { log: &log, holder: Holder::Device(s.a.id, &s.a.wrap), vault_key: Some(&s.vault_key), min_epoch: 0 };
        assert_eq!(&open_item(&opener, entry, &[]).unwrap().plaintext[..], &[entry.header().device.0[0]; 8]);
    }
    for sequence in [4, 7, 10] {
        assert_eq!(log.accept(&s.entries[sequence]), Err(LogError::BeforeStart { sequence: sequence as u64 }));
    }
}

#[test]
fn a_checkpoint_needs_two_different_devices_of_its_key_chain() {
    let s = scene();
    let cp = s.checkpoint();
    let first = s.a.key.verifying_key();
    let by_a = cp.sign(s.a.id, &s.a.key);
    assert_eq!(cp.verify(s.a.id, &first, &[by_a]).unwrap_err(), CheckpointError::NotEnoughSigners(1));
    // One device signing twice counts once.
    assert_eq!(cp.verify(s.a.id, &first, &[by_a, by_a]).unwrap_err(), CheckpointError::NotEnoughSigners(1));
    // A device the key entries do not add.
    let outsider = Device::new(9);
    assert_eq!(cp.verify(s.a.id, &first, &[by_a, cp.sign(outsider.id, &outsider.key)]).unwrap_err(), CheckpointError::UnknownSigner(outsider.id));
    // b's signature of another checkpoint, and b's id with c's signature.
    let mut other = scene();
    other.write(X, 1, 3, &[]);
    let of_other = other.checkpoint().sign(s.b.id, &s.b.key);
    assert_eq!(cp.verify(s.a.id, &first, &[by_a, of_other]).unwrap_err(), CheckpointError::BadSignature(s.b.id));
    let mut forged = cp.sign(s.c.id, &s.c.key).to_bytes();
    forged[2..18].copy_from_slice(&s.b.id.0);
    let forged = CheckpointSignature::from_bytes(&forged).unwrap();
    assert_eq!(cp.verify(s.a.id, &first, &[by_a, forged]).unwrap_err(), CheckpointError::BadSignature(s.b.id));
    assert!(cp.verify(s.a.id, &first, &[by_a, cp.sign(s.c.id, &s.c.key)]).is_ok());
    let many = vec![by_a; MAX_DEVICES + 1];
    assert_eq!(cp.verify(s.a.id, &first, &many).unwrap_err(), CheckpointError::TooManySignatures(MAX_DEVICES + 1));
}

#[test]
fn a_checkpoint_whose_key_chain_does_not_start_at_the_first_device_is_refused() {
    let s = scene();
    let cp = s.checkpoint();
    let signatures = [cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)];
    // The device that enrolls this one names b as the first device, or a with b's key.
    assert_eq!(cp.verify(s.b.id, &s.b.key.verifying_key(), &signatures).unwrap_err(), CheckpointError::KeyChain(LogError::BadFirstEntry));
    assert_eq!(cp.verify(s.a.id, &s.b.key.verifying_key(), &signatures).unwrap_err(), CheckpointError::KeyChain(LogError::BadFirstEntry));

    // A vault whose first device is x, holding a, b and c: its checkpoint does not verify for a
    // device that was told a is the first.
    let x = Device::new(7);
    let (mut log, _) = new_log(&x);
    for d in [&s.a, &s.b, &s.c] {
        log.accept(&sign_next(&log, &x, &d.add(0))).unwrap();
    }
    let rival = Checkpoint::build(&log, &[]).unwrap();
    let signatures = [rival.sign(s.a.id, &s.a.key), rival.sign(s.b.id, &s.b.key)];
    assert!(rival.verify(x.id, &x.key.verifying_key(), &signatures).is_ok());
    assert_eq!(rival.verify(s.a.id, &s.a.key.verifying_key(), &signatures).unwrap_err(), CheckpointError::KeyChain(LogError::BadFirstEntry));
}

/// The byte form of a checkpoint at `head` with `key_entries` and no item, as a back end could
/// serve it.
fn checkpoint_bytes(head: &Entry, key_entries: &[&Entry]) -> Vec<u8> {
    with_items(head, key_entries, &[])
}

/// The byte form of a checkpoint at `head` with `key_entries` and `items`, each in the form
/// [`item_bytes`] writes.
fn with_items(head: &Entry, key_entries: &[&Entry], items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = 1u16.to_be_bytes().to_vec();
    out.extend_from_slice(&VAULT.0);
    out.extend_from_slice(&head.header().sequence.to_be_bytes());
    out.extend_from_slice(&head.hash().0);
    out.push(key_entries.len() as u8);
    for entry in key_entries {
        let bytes = entry.to_bytes();
        out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(&bytes);
    }
    out.extend_from_slice(&(items.len() as u32).to_be_bytes());
    for item in items {
        out.extend_from_slice(item);
    }
    out
}

/// One item's state in a checkpoint's byte form: its id byte, delete bound, the latest counter of
/// each (device number, counter) and each current (device number, counter, sequence), with zero
/// entry and wrap-set hashes.
fn item_bytes(item: u8, deleted_below: u64, latest: &[(u8, u64)], current: &[(u8, u64, u64)]) -> Vec<u8> {
    let mut out = [item; 16].to_vec();
    out.extend_from_slice(&deleted_below.to_be_bytes());
    out.push(latest.len() as u8);
    for &(n, counter) in latest {
        out.extend_from_slice(&[n; 16]);
        out.extend_from_slice(&counter.to_be_bytes());
    }
    out.push(current.len() as u8);
    for &(n, counter, sequence) in current {
        out.extend_from_slice(&[n; 16]);
        out.extend_from_slice(&counter.to_be_bytes());
        out.extend_from_slice(&sequence.to_be_bytes());
        out.extend_from_slice(&[0; 32]);
        out.extend_from_slice(&[0; 32]);
    }
    out
}

#[test]
fn item_states_in_another_form_than_a_tracker_writes_are_refused() {
    let s = scene();
    let e = &s.entries;
    let keys = [&e[0], &e[1], &e[2], &e[3]];
    let read = |items: &[Vec<u8>]| Checkpoint::from_bytes(&with_items(&e[3], &keys, items)).map(|c| c.items().count());
    let malformed = Err(DecodeError::Malformed("checkpoint item"));
    assert_eq!(read(&[item_bytes(1, 0, &[(1, 2), (2, 1)], &[(1, 2, 3), (2, 1, 2)]), item_bytes(2, 3, &[], &[])]), Ok(2));
    let cases = [
        ("a zero counter", vec![item_bytes(1, 0, &[(1, 0)], &[])]),
        ("counters out of device order", vec![item_bytes(1, 0, &[(2, 1), (1, 1)], &[])]),
        ("a current version that is not its writer's latest", vec![item_bytes(1, 0, &[(1, 2)], &[(1, 1, 3)])]),
        ("a current version with no counter", vec![item_bytes(1, 0, &[(1, 1)], &[(2, 1, 3)])]),
        ("a current version past the checkpoint", vec![item_bytes(1, 0, &[(1, 1)], &[(1, 1, 4)])]),
        ("a current version below the delete bound", vec![item_bytes(1, 3, &[(1, 1)], &[(1, 1, 2)])]),
        ("a delete bound past the checkpoint", vec![item_bytes(1, 4, &[(1, 1)], &[])]),
        ("an item with neither a counter nor a delete", vec![item_bytes(1, 0, &[], &[])]),
        ("items out of order", vec![item_bytes(2, 0, &[(1, 1)], &[]), item_bytes(1, 0, &[(1, 1)], &[])]),
        ("the same item twice", vec![item_bytes(1, 0, &[(1, 1)], &[]), item_bytes(1, 0, &[(1, 1)], &[])]),
    ];
    for (name, items) in cases {
        assert_eq!(read(&items), malformed, "{name}");
    }
    let mut seventeen = item_bytes(1, 0, &[(1, 1)], &[]);
    seventeen[16 + 8] = MAX_DEVICES as u8 + 1;
    assert_eq!(read(&[seventeen]), malformed);
    let mut keys_byte = checkpoint_bytes(&e[3], &keys);
    keys_byte[2 + 16 + 8 + 32] = MAX_DEVICES as u8 + 2;
    assert_eq!(Checkpoint::from_bytes(&keys_byte), Err(DecodeError::Malformed("checkpoint key entries")));
}

/// The error `verify` gives for `bytes`, read as a checkpoint, for a device told that a is the
/// vault's first device.
fn key_chain_error(s: &Scene, bytes: &[u8]) -> CheckpointError {
    let cp = Checkpoint::from_bytes(bytes).unwrap();
    cp.verify(s.a.id, &s.a.key.verifying_key(), &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]).unwrap_err()
}

#[test]
fn key_entries_that_do_not_chain_from_the_first_device_are_refused() {
    let s = scene();
    let e = &s.entries;
    // The checkpoint at c's device add, sequence 3, verifies as a back end serves it.
    let genuine = checkpoint_bytes(&e[3], &[&e[0], &e[1], &e[2], &e[3]]);
    assert_eq!(Checkpoint::from_bytes(&genuine).unwrap(), Checkpoint::build(&replay(&s, &e[..4]), []).unwrap());
    let cp = Checkpoint::from_bytes(&genuine).unwrap();
    assert!(cp.verify(s.a.id, &s.a.key.verifying_key(), &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]).is_ok());

    // A head hash that is not the hash of the key entry at the head's sequence.
    let mut changed = genuine.clone();
    changed[2 + 16 + 8] ^= 1;
    assert_eq!(key_chain_error(&s, &changed), CheckpointError::KeyChain(LogError::Fork { sequence: 3 }));
    // c's device add signed by d, which no entry adds.
    let d = Device::new(4);
    let by_d = sign_next(&replay(&s, &e[..3]), &d, &s.c.add(0));
    assert_eq!(
        key_chain_error(&s, &checkpoint_bytes(&by_d, &[&e[0], &e[1], &e[2], &by_d])),
        CheckpointError::KeyChain(LogError::UnknownDevice(d.id))
    );
    // The recovery key moved after b's add.
    assert_eq!(key_chain_error(&s, &checkpoint_bytes(&e[2], &[&e[0], &e[2], &e[1]])), CheckpointError::KeyChain(LogError::Fork { sequence: 1 }));
    // A recovery key at 1 that does not chain to the first device's add.
    let recovery = WrapSecretKey::from_seed(&[0xEE; 32]);
    let unchained = Entry::sign(VAULT, 1, EntryHash([5; 32]), s.a.id, &s.a.key, &EntryDraft::recovery_key(recovery.public_key(), 0));
    assert_eq!(key_chain_error(&s, &checkpoint_bytes(&e[2], &[&e[0], &unchained, &e[2]])), CheckpointError::KeyChain(LogError::Fork { sequence: 1 }));
    // A key list that does not start with the first device's add.
    assert_eq!(key_chain_error(&s, &checkpoint_bytes(&e[2], &[&e[1], &e[2]])), CheckpointError::KeyChain(LogError::BadFirstEntry));
    // A key entry past the checkpoint.
    assert_eq!(
        key_chain_error(&s, &checkpoint_bytes(&e[2], &[&e[0], &e[1], &e[2], &e[3]])),
        CheckpointError::KeyChain(LogError::Gap { expected: 2, found: 3 })
    );
    // An item version among the key entries is refused when the bytes are read.
    assert_eq!(Checkpoint::from_bytes(&checkpoint_bytes(&e[4], &[&e[0], &e[4]])), Err(DecodeError::Malformed("checkpoint key entry")));
}

#[test]
fn a_current_version_hash_that_conflicts_with_a_held_sequence_is_refused() {
    let s = scene();
    let e = &s.entries;
    let keys = [&e[0], &e[1], &e[2], &e[3]];
    for sequence in [0, 2, 11] {
        let item = item_bytes(1, 0, &[(1, 1)], &[(1, 1, sequence)]);
        assert_eq!(key_chain_error(&s, &with_items(&e[11], &keys, &[item])), CheckpointError::KeyChain(LogError::Fork { sequence }));
    }
    // Two current versions at sequence 5 name different entry hashes.
    let mut item = item_bytes(1, 0, &[(1, 1), (2, 1)], &[(1, 1, 5), (2, 1, 5)]);
    let second_hash_at = item.len() - 32 - 32;
    item[second_hash_at] = 1;
    assert_eq!(key_chain_error(&s, &with_items(&e[11], &keys, &[item])), CheckpointError::KeyChain(LogError::Fork { sequence: 5 }));

    // Y's current version is also the checkpoint's head at sequence 8.
    let log = replay(&s, &e[..9]);
    let mut y = ItemVersions::new(Y);
    for entry in &e[7..9] {
        y.apply(&log, entry).unwrap();
    }
    let cp = Checkpoint::build(&log, [&y]).unwrap();
    let mut bytes = cp.to_bytes();
    let hash_at = bytes.len() - 32 - 32;
    bytes[hash_at] ^= 1;
    assert_eq!(key_chain_error(&s, &bytes), CheckpointError::KeyChain(LogError::Fork { sequence: 8 }));
}

#[test]
fn an_item_state_that_names_a_writer_outside_the_vault_is_refused() {
    let s = scene();
    let cp = s.checkpoint();
    let mut bytes = cp.to_bytes();
    // Y precedes Z, whose state has one latest counter and no current version. Y has one
    // current record: device, counter, sequence, entry hash and wrap-set hash.
    let y_end = bytes.len() - (16 + 8 + 1 + 16 + 8 + 1);
    let current_at = y_end - (16 + 8 + 8 + 32 + 32);
    let writer_at = current_at - 1 - 8 - 16;
    assert_eq!(&bytes[writer_at..writer_at + 16], &s.a.id.0);
    assert_eq!(&bytes[current_at..current_at + 16], &s.a.id.0);
    bytes[writer_at..writer_at + 16].copy_from_slice(&[0x77; 16]);
    bytes[current_at..current_at + 16].copy_from_slice(&[0x77; 16]);
    let changed = Checkpoint::from_bytes(&bytes).unwrap();
    let signatures = [changed.sign(s.a.id, &s.a.key), changed.sign(s.b.id, &s.b.key)];
    assert_eq!(changed.verify(s.a.id, &s.a.key.verifying_key(), &signatures).unwrap_err(), CheckpointError::UnknownWriter(DeviceId([0x77; 16])));
}

#[test]
fn a_device_behind_a_delete_takes_tombstones_only_for_the_versions_the_checkpoint_shows_deleted() {
    let s = scene();
    let cp = s.checkpoint();
    let verified = cp.verify(s.a.id, &s.a.key.verifying_key(), &[cp.sign(s.a.id, &s.a.key), cp.sign(s.c.id, &s.c.key)]).unwrap();
    // c last synced at sequence 6; the back end now serves Y's first version (7) and Z's version
    // (10) without their bodies.
    let mut log = replay(&s, &s.entries[..7]);
    let y_first = s.entries[7].tombstone();
    let y_second = s.entries[8].tombstone();
    let z_version = s.entries[10].tombstone();
    let before = log.len();
    assert_eq!(log.accept_tombstone(&y_second, &verified), Err(LogError::NotDeleted));
    assert_eq!(log.len(), before);
    // A later delete of Y below 10 covers the delete at 9 too, which keeps its body all the same.
    let mut later = scene();
    later.delete(Y, 1, 10);
    let cp = later.checkpoint();
    let later = cp.verify(s.a.id, &s.a.key.verifying_key(), &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]).unwrap();
    let mut at_delete = replay(&s, &s.entries[..9]);
    assert_eq!(at_delete.accept_tombstone(&s.entries[9].tombstone(), &later), Err(LogError::NotRemovable));
    assert_eq!(at_delete.len(), 9);
    assert_eq!(log.accept_tombstone(&y_first, &verified), Ok(Accepted::Appended));
    assert_eq!(log.accept_tombstone(&y_first, &verified), Ok(Accepted::AlreadyHeld));
    for entry in &s.entries[8..10] {
        log.accept(entry).unwrap();
    }
    assert_eq!(log.accept_tombstone(&z_version, &verified), Ok(Accepted::Appended));
    log.accept(&s.entries[11]).unwrap();
    assert_eq!(log.head(), s.log.head());
    // Past the delete, the trackers continue from the checkpoint, not from Y's removed basis.
    for item in [X, Y, Z] {
        let tracker = ItemVersions::from_checkpoint(&verified, &log, item).unwrap();
        assert_eq!(tracker.current(), s.track(&s.log, item).current(), "{item:?}");
    }

    // A checkpoint of another vault, or of a log whose first device is another one.
    let x = Device::new(7);
    let (mut x_log, _) = new_log(&x);
    for d in [&s.a, &s.b] {
        x_log.accept(&sign_next(&x_log, &x, &d.add(0))).unwrap();
    }
    let rival = Checkpoint::build(&x_log, &[]).unwrap();
    let rival = rival.verify(x.id, &x.key.verifying_key(), &[rival.sign(s.a.id, &s.a.key), rival.sign(s.b.id, &s.b.key)]).unwrap();
    let mut behind = replay(&s, &s.entries[..7]);
    assert_eq!(behind.accept_tombstone(&y_first, &rival), Err(LogError::OtherCheckpoint));
}

#[test]
fn an_already_held_tombstone_binds_the_checkpoint_at_the_next_sequence() {
    let s = scene();
    let cp = s.checkpoint();
    let verified = cp.verify(s.a.id, &s.a.key.verifying_key(), &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]).unwrap();
    let mut log = replay(&s, &s.entries[..11]);
    assert_eq!(log.len(), verified.position().sequence);
    assert_eq!(log.accept_tombstone(&s.entries[7].tombstone(), &verified), Ok(Accepted::AlreadyHeld));
    let rival = sign_next(&log, &s.b, &EntryDraft::delete(Z, 10, 0));
    assert_eq!(log.accept(&rival), Err(LogError::Fork { sequence: 11 }));
    assert_eq!(log.accept(&s.entries[11]), Ok(Accepted::Appended));
}

#[test]
fn after_a_tombstone_the_entry_at_the_checkpoints_sequence_must_have_its_hash() {
    let s = scene();
    let cp = s.checkpoint();
    let verified = cp.verify(s.a.id, &s.a.key.verifying_key(), &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]).unwrap();
    let mut log = replay(&s, &s.entries[..7]);
    log.accept_tombstone(&s.entries[7].tombstone(), &verified).unwrap();
    for entry in &s.entries[8..11] {
        log.accept(entry).unwrap();
    }
    // A delete at 11 below 10, in place of the one the checkpoint's devices signed.
    let rival = sign_next(&log, &s.b, &EntryDraft::delete(Z, 10, 0));
    assert_eq!(log.accept(&rival), Err(LogError::Fork { sequence: 11 }));
    assert_eq!(log.accept(&s.entries[11]), Ok(Accepted::Appended));

    // A log already past the checkpoint takes a tombstone only when it holds the checkpoint's
    // head.
    let mut forked = replay(&s, &s.entries[..11]);
    forked.accept(&rival).unwrap();
    assert_eq!(forked.accept_tombstone(&s.entries[7].tombstone(), &verified), Err(LogError::Fork { sequence: 11 }));

    // A checkpoint at 12 of a chain with the rival delete at 11. Both checkpoints bind a log that
    // takes tombstones with them, in either order, so the rival is refused at 11 even though the
    // log would then reach the later checkpoint's hash.
    let mut f = scene();
    f.log = replay(&f, &f.entries[..11]);
    f.entries.truncate(11);
    f.delete(Z, 2, 10);
    f.write(X, 1, 3, &[]);
    let fork_cp = f.checkpoint();
    let fork = fork_cp.verify(s.a.id, &s.a.key.verifying_key(), &[fork_cp.sign(s.a.id, &s.a.key), fork_cp.sign(s.b.id, &s.b.key)]).unwrap();
    for order in [[&fork, &verified], [&verified, &fork]] {
        let mut log = replay(&s, &s.entries[..7]);
        assert_eq!(log.accept_tombstone(&s.entries[7].tombstone(), order[0]), Ok(Accepted::Appended));
        assert_eq!(log.accept_tombstone(&s.entries[7].tombstone(), order[1]), Ok(Accepted::AlreadyHeld));
        for entry in &f.entries[8..11] {
            log.accept(entry).unwrap();
        }
        assert_eq!(log.accept(&f.entries[11]), Err(LogError::Fork { sequence: 11 }));
    }
}

#[test]
fn a_log_started_from_a_checkpoint_refuses_unrecorded_entries_before_it_and_compares_heads_after_it() {
    let s = scene();
    let cp = s.checkpoint();
    let verified = cp.verify(s.a.id, &s.a.key.verifying_key(), &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]).unwrap();
    let mut log = Log::from_checkpoint(&verified);
    assert_eq!(log.start(), 11);
    assert_eq!(log.accept(&s.entries[2]), Ok(Accepted::AlreadyHeld));
    assert_eq!(log.accept(&s.entries[11]), Ok(Accepted::AlreadyHeld));
    assert_eq!(log.accept(&s.entries[5]), Ok(Accepted::AlreadyHeld));
    assert_eq!(log.accept(&s.entries[4]), Err(LogError::BeforeStart { sequence: 4 }));
    let rival = Entry::sign(VAULT, 2, s.entries[1].hash(), s.a.id, &s.a.key, &s.c.add(0));
    assert_eq!(log.accept(&rival), Err(LogError::Fork { sequence: 2 }));
    let at = |sequence: usize| Some(Position { sequence: sequence as u64, hash: s.entries[sequence].hash() });
    assert_eq!(log.compare(at(5)), Comparison::Behind);
    assert_eq!(log.compare(at(11)), Comparison::Same);

    // A head from before the checkpoint is neither ahead nor a fork, and does not confirm.
    let mut book = HeadBook::new(VAULT);
    book.record(&log, SignedHead::sign(VAULT, s.b.id, at(5).unwrap(), 1_000, &s.b.key), 1_000).unwrap();
    let report = book.report(&log, s.c.id, None, 1_000, FRESH_HEAD_MS);
    assert!(report.ahead.is_empty() && report.forked.is_empty());
    assert!(matches!(report.view, ViewCheck::Unconfirmed { .. }));
    // Nor does a head at a key entry the log keeps, though its hash matches.
    let mut at_key = HeadBook::new(VAULT);
    at_key.record(&log, SignedHead::sign(VAULT, s.b.id, at(2).unwrap(), 1_000, &s.b.key), 1_000).unwrap();
    let report = at_key.report(&log, s.c.id, None, 1_000, FRESH_HEAD_MS);
    assert!(report.ahead.is_empty() && report.forked.is_empty());
    assert!(matches!(report.view, ViewCheck::Unconfirmed { .. }));
    book.record(&log, SignedHead::sign(VAULT, s.b.id, at(11).unwrap(), 1_000, &s.b.key), 1_000).unwrap();
    assert!(matches!(book.report(&log, s.c.id, None, 1_000, FRESH_HEAD_MS).view, ViewCheck::Confirmed { .. }));
}

#[test]
fn a_tracker_starts_from_a_checkpoint_only_on_a_log_that_holds_its_head() {
    let s = scene();
    let cp = s.checkpoint();
    let verified = cp.verify(s.a.id, &s.a.key.verifying_key(), &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]).unwrap();
    let behind = replay(&s, &s.entries[..9]);
    assert_eq!(ItemVersions::from_checkpoint(&verified, &behind, X), Err(MergeError::CheckpointNotInLog));
    let tracker = ItemVersions::from_checkpoint(&verified, &s.log, X).unwrap();
    // Entries up to the checkpoint are behind the tracker.
    let mut t = tracker.clone();
    assert_eq!(t.apply(&s.log, &s.entries[6]), Err(MergeError::OutOfOrder));
    assert_eq!(t, tracker);
}

#[test]
fn a_checkpoint_is_built_only_from_trackers_that_match_the_log() {
    let s = scene();
    let short = replay(&s, &s.entries[..9]);
    let y = s.track(&s.log, Y);
    assert_eq!(Checkpoint::build(&short, [&y]), Err(CheckpointError::TrackerAhead(Y)));
    let x = s.track(&s.log, X);
    assert_eq!(Checkpoint::build(&s.log, [&x, &x]), Err(CheckpointError::DuplicateItem(X)));
    let empty = Log::new(VAULT, s.a.id, s.a.key.verifying_key());
    assert_eq!(Checkpoint::build(&empty, []), Err(CheckpointError::EmptyLog));
    // A tracker that has applied nothing is left out.
    let untouched = ItemVersions::new(ItemId([0x0D; 16]));
    assert_eq!(Checkpoint::build(&s.log, [&untouched]).unwrap().items().count(), 0);
}

#[test]
fn a_delete_removes_the_versions_below_its_bound_and_keeps_the_counters() {
    let mut s = scene();
    let y = s.track(&s.log, Y);
    assert_eq!(current_ids(&y), vec![id(1, 2)]);
    assert_eq!(y.deleted_below(), 8);
    let z = s.track(&s.log, Z);
    assert!(z.current().is_empty());
    // b's next version of Z must pass its deleted one, as on every other device.
    let again = s.write(Z, 2, 1, &[]);
    let mut t = z.clone();
    assert_eq!(t.apply(&s.log, &again), Err(MergeError::CounterNotIncreasing));
    assert_eq!(t, z);
}

#[test]
fn a_delete_must_name_a_bound_from_one_up_to_its_own_sequence() {
    let s = scene();
    let mut log = s.log.clone();
    let next = log.len();
    for below in [0, next + 1] {
        let entry = sign_next(&log, &s.a, &EntryDraft::delete(Y, below, 0));
        assert_eq!(log.accept(&entry), Err(LogError::BadDelete), "{below}");
    }
    let mut with_counter = EntryDraft::delete(Y, 1, 0).to_bytes();
    // The counter, after the version, the kind, the time and the item.
    with_counter[2 + 2 + 8 + 16 + 7] = 1;
    let entry = sign_next(&log, &s.a, &EntryDraft::from_bytes(&with_counter).unwrap());
    assert_eq!(log.accept(&entry), Err(LogError::BadDelete));
    let mut short = EntryDraft::delete(Y, 1, 0).to_bytes();
    short.truncate(short.len() - 1);
    let len_at = short.len() - 7 - 4;
    short[len_at..len_at + 4].copy_from_slice(&7u32.to_be_bytes());
    let entry = sign_next(&log, &s.a, &EntryDraft::from_bytes(&short).unwrap());
    assert_eq!(log.accept(&entry), Err(LogError::BadDelete));
    assert_eq!(log.len(), next);
    let entry = sign_next(&log, &s.a, &EntryDraft::delete(Y, next, 0));
    assert_eq!(log.accept(&entry), Ok(Accepted::Appended));
}

#[test]
fn a_tombstone_reads_back_with_the_entrys_hash_and_signature() {
    let s = scene();
    let tombstone = s.entries[7].tombstone();
    let bytes = tombstone.to_bytes();
    assert_eq!(bytes.len(), TOMBSTONE_LEN);
    let read = Tombstone::from_bytes(&bytes).unwrap();
    assert_eq!(read, tombstone);
    assert_eq!(read.hash(), s.entries[7].hash());
    assert!(read.signed_by(&s.a.key.verifying_key()));
    assert!(!read.signed_by(&s.b.key.verifying_key()));
    assert_eq!(Tombstone::from_bytes(&bytes[..TOMBSTONE_LEN - 1]), Err(DecodeError::Truncated));
    // The body length is the header's last field.
    let mut over = bytes;
    over[TOMBSTONE_LEN - 64 - 4..TOMBSTONE_LEN - 64].copy_from_slice(&(MAX_BODY as u32 + 1).to_be_bytes());
    assert_eq!(Tombstone::from_bytes(&over), Err(DecodeError::BodyTooLarge(MAX_BODY as u32 + 1)));
    let signature = CheckpointSignature::from_bytes(&s.checkpoint().sign(s.a.id, &s.a.key).to_bytes()).unwrap();
    assert_eq!(signature.to_bytes().len(), CHECKPOINT_SIGNATURE_LEN);
}
