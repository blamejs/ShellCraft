//! Checkpoints, deletes and tombstones: a new device that starts from a checkpoint the enrolling
//! device and another device signed, the checks on the checkpoint's signatures and key entries, a device behind a delete
//! that takes tombstones for the removed versions, and the trackers that continue from a
//! checkpoint.

use craft_vault::{
    Accepted, Basis, BatchLimits, CHECKPOINT_FORMAT_VERSION, CHECKPOINT_SIGNATURE_LEN, Checkpoint, CheckpointError, CheckpointSignature, Class,
    Comparison, DecodeError, DeviceId, Enrollment, Entry, EntryDraft, EntryHash, EntryKind, FRESH_HEAD_MS, HeadBook, Holder, ItemContext, ItemId,
    ItemKey, ItemVersions, KeyEntryList, Log, LogError, MAX_BODY, MAX_DEVICES, MergeError, Opener, Outbox, OutboxError, Position, Scope, SignedHead,
    SubmissionProgress, TOMBSTONE_LEN, Tombstone, VaultId, VaultKey, VerifiedCheckpoint, VerifyingKey, VersionId, ViewCheck, WrapSecretKey,
    WrapStore, check_wraps, open_item, seal_under_vault_key, seal_wrapped,
};

use crate::support::{Device, TestRng, VAULT, append, item, new_log, sign_next};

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

/// What a device enrolled by `by` learns, when `head` is the enrolling device's head and `log` holds
/// the entries up to it.
fn enrolled(log: &Log, by: &Device, head: Position) -> Enrollment {
    let (first_device, first_key) = log.first_device();
    let key_entries = KeyEntryList::new(KeyEntryList::of(log).positions().filter(|p| p.sequence <= head.sequence)).unwrap();
    Enrollment { vault: VAULT, first_device, first_key: *first_key, device: by.id, key: by.key.verifying_key(), head, key_entries }
}

/// The key-entry list of `entries`' positions.
fn listing(entries: &[&Entry]) -> KeyEntryList {
    KeyEntryList::new(entries.iter().map(|e| at(e))).unwrap()
}

/// The position of `entry`.
fn at(entry: &Entry) -> Position {
    Position { sequence: entry.header().sequence, hash: entry.hash() }
}

/// `cp` verified for a device that a enrolls at the checkpoint's own entry, with a's and b's
/// signatures.
fn verified_by_a_and_b(s: &Scene, cp: &Checkpoint) -> Result<VerifiedCheckpoint, CheckpointError> {
    cp.verify(&enrolled(&s.log, &s.a, cp.position()), &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)])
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
    // b enrolls the new device at its head.
    let verified = read.verify(&enrolled(&s.log, &s.b, s.log.head().unwrap()), &signatures).unwrap();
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
    let verified = verified_by_a_and_b(&s, &cp).unwrap();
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
    let first = enrolled(&s.log, &s.a, cp.position());
    let by_a = cp.sign(s.a.id, &s.a.key);
    assert_eq!(cp.verify(&first, &[by_a]).unwrap_err(), CheckpointError::NotEnoughSigners(1));
    // One device signing twice counts once.
    assert_eq!(cp.verify(&first, &[by_a, by_a]).unwrap_err(), CheckpointError::NotEnoughSigners(1));
    // A device the key entries do not add.
    let outsider = Device::new(9);
    assert_eq!(cp.verify(&first, &[by_a, cp.sign(outsider.id, &outsider.key)]).unwrap_err(), CheckpointError::UnknownSigner(outsider.id));
    // b's signature of another checkpoint, and b's id with c's signature.
    let mut other = scene();
    other.write(X, 1, 3, &[]);
    let of_other = other.checkpoint().sign(s.b.id, &s.b.key);
    assert_eq!(cp.verify(&first, &[by_a, of_other]).unwrap_err(), CheckpointError::BadSignature(s.b.id));
    let mut forged = cp.sign(s.c.id, &s.c.key).to_bytes();
    forged[2..18].copy_from_slice(&s.b.id.0);
    let forged = CheckpointSignature::from_bytes(&forged).unwrap();
    assert_eq!(cp.verify(&first, &[by_a, forged]).unwrap_err(), CheckpointError::BadSignature(s.b.id));
    assert!(cp.verify(&first, &[by_a, cp.sign(s.c.id, &s.c.key)]).is_ok());
    let many = vec![by_a; MAX_DEVICES + 1];
    assert_eq!(cp.verify(&first, &many).unwrap_err(), CheckpointError::TooManySignatures(MAX_DEVICES + 1));
}

#[test]
fn a_checkpoint_whose_key_chain_does_not_start_at_the_first_device_is_refused() {
    let s = scene();
    let cp = s.checkpoint();
    let signatures = [cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)];
    // The device that enrolls this one names b as the first device, or a with b's key.
    let honest = enrolled(&s.log, &s.a, cp.position());
    let b_first = Enrollment { first_device: s.b.id, first_key: s.b.key.verifying_key(), ..honest.clone() };
    assert_eq!(cp.verify(&b_first, &signatures).unwrap_err(), CheckpointError::KeyChain(LogError::BadFirstEntry));
    let a_with_b_key = Enrollment { first_key: s.b.key.verifying_key(), ..honest };
    assert_eq!(cp.verify(&a_with_b_key, &signatures).unwrap_err(), CheckpointError::KeyChain(LogError::BadFirstEntry));

    // A vault whose first device is x, holding a, b and c: its checkpoint does not verify for a
    // device that was told a is the first.
    let x = Device::new(7);
    let (mut log, _) = new_log(&x);
    for d in [&s.a, &s.b, &s.c] {
        log.accept(&sign_next(&log, &x, &d.add(0))).unwrap();
    }
    let rival = Checkpoint::build(&log, &[]).unwrap();
    let signatures = [rival.sign(s.a.id, &s.a.key), rival.sign(s.b.id, &s.b.key)];
    let of_x = enrolled(&log, &s.a, rival.position());
    assert!(rival.verify(&of_x, &signatures).is_ok());
    let of_a = Enrollment { first_device: s.a.id, first_key: s.a.key.verifying_key(), ..of_x };
    assert_eq!(rival.verify(&of_a, &signatures).unwrap_err(), CheckpointError::KeyChain(LogError::BadFirstEntry));
}

/// The honest scene with two more versions of X, at 12 and 13, and a fork of it in which b, whose
/// key was stolen, adds a device `rogue` at 12, with the checkpoint of the fork at that add.
fn stolen_key_fork(rogue: &Device) -> (Scene, Checkpoint) {
    let mut honest = scene();
    honest.write(X, 1, 3, &[]);
    honest.write(X, 1, 4, &[(1, 3)]);
    let mut forked = scene();
    let add = sign_next(&forked.log, &forked.b, &rogue.add(0));
    append(&mut forked.log, &mut forked.entries, add);
    let checkpoint = forked.checkpoint();
    assert_eq!(checkpoint.position().sequence, 12);
    (honest, checkpoint)
}

#[test]
fn one_stolen_device_key_cannot_vouch_for_a_device_it_adds_in_a_checkpoint() {
    let rogue = Device::new(9);
    let (s, forged) = stolen_key_fork(&rogue);
    let signatures = [forged.sign(s.b.id, &s.b.key), forged.sign(rogue.id, &rogue.key)];
    let head = s.log.head().unwrap();
    assert_eq!(head.sequence, 13);
    // No enrolling device lists the add at 12, b included, whose signature counts.
    for by in [&s.a, &s.b, &s.c] {
        assert_eq!(forged.verify(&enrolled(&s.log, by, head), &signatures).unwrap_err(), CheckpointError::KeyChain(LogError::Fork { sequence: 12 }));
    }
    // With a list that holds the add, as if a or c held the fork, they did not sign it.
    let mut fork_list: Vec<Position> = KeyEntryList::of(&s.log).positions().collect();
    fork_list.push(forged.position());
    for by in [&s.a, &s.c] {
        let on_fork = Enrollment { key_entries: KeyEntryList::new(fork_list.clone()).unwrap(), ..enrolled(&s.log, by, head) };
        assert_eq!(forged.verify(&on_fork, &signatures).unwrap_err(), CheckpointError::EnrollerDidNotSign(by.id));
    }
    // A device b enrolled before the add has a head before the forged checkpoint.
    let before = at(&s.entries[11]);
    assert_eq!(forged.verify(&enrolled(&s.log, &s.b, before), &signatures).unwrap_err(), CheckpointError::PastEnrollmentHead);
    // With b as the enrolling device and that list, the log started from the forged checkpoint
    // cannot reach the enrolling device's head at 13.
    let on_fork = Enrollment { key_entries: KeyEntryList::new(fork_list).unwrap(), ..enrolled(&s.log, &s.b, head) };
    let verified = forged.verify(&on_fork, &signatures).unwrap();
    let mut log = Log::from_checkpoint(&verified);
    let at_head = sign_next(&log, &s.b, &EntryDraft::delete(Z, 1, 0));
    assert_eq!(log.accept(&at_head), Err(LogError::Fork { sequence: 13 }));
    assert!(!log.holds(head));

    // A device that holds the honest log refuses the forged add at 12, and one that has not
    // reached 12 does not count the rogue device's signature.
    assert_eq!(forged.verify_with_log(&s.log, &signatures).unwrap_err(), CheckpointError::KeyChain(LogError::Fork { sequence: 12 }));
    let at_11 = replay(&s, &s.entries[..12]);
    assert_eq!(forged.verify_with_log(&at_11, &signatures).unwrap_err(), CheckpointError::NotEnoughSigners(1));
    // Nor does it take key entries it holds other entries for, at the honest head, whoever signed.
    let e = &s.entries;
    let in_place_of_5 = Entry::sign(VAULT, 5, e[4].hash(), s.b.id, &s.b.key, &rogue.add(0));
    let rewritten = Checkpoint::from_bytes(&checkpoint_bytes(&e[11], &[&e[0], &e[1], &e[2], &e[3], &in_place_of_5])).unwrap();
    let both = [rewritten.sign(s.a.id, &s.a.key), rewritten.sign(s.b.id, &s.b.key)];
    assert_eq!(rewritten.verify_with_log(&s.log, &both).unwrap_err(), CheckpointError::KeyChain(LogError::Fork { sequence: 5 }));
}

/// The scene with a version of X at 12, a's add of a device d at 13 and another version of X at 14.
fn scene_with_a_later_add() -> Scene {
    let mut s = scene();
    s.write(X, 1, 3, &[]);
    let add = sign_next(&s.log, &s.a, &Device::new(4).add(0));
    append(&mut s.log, &mut s.entries, add);
    s.write(X, 1, 4, &[]);
    s
}

/// The checkpoint at `s`'s entry `at` with `key_entries` and no item, and a's and b's signatures.
fn signed_by_a_and_b(s: &Scene, at: usize, key_entries: &[&Entry]) -> (Checkpoint, [CheckpointSignature; 2]) {
    let cp = Checkpoint::from_bytes(&checkpoint_bytes(&s.entries[at], key_entries)).unwrap();
    let signatures = [cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)];
    (cp, signatures)
}

#[test]
fn the_enrolling_devices_stolen_key_cannot_add_a_device_at_an_old_sequence_in_a_checkpoint() {
    let s = scene_with_a_later_add();
    let e = &s.entries;
    let rogue = Device::new(9);
    // b's stolen key signs an add of the rogue device in place of the item version at 7, whose
    // neighbors are item versions, in a checkpoint at an entry the honest log holds.
    let forged_add = Entry::sign(VAULT, 7, e[6].hash(), s.b.id, &s.b.key, &rogue.add(0));
    for position in [&e[11], &e[14]] {
        let keys: Vec<&Entry> =
            [&e[0], &e[1], &e[2], &e[3], &forged_add, &e[13]].into_iter().filter(|k| at(k).sequence <= at(position).sequence).collect();
        let forged = Checkpoint::from_bytes(&checkpoint_bytes(position, &keys)).unwrap();
        let signatures = [forged.sign(s.b.id, &s.b.key), forged.sign(rogue.id, &rogue.key)];
        let refused = forged.verify(&enrolled(&s.log, &s.b, at(&e[14])), &signatures).unwrap_err();
        assert_eq!(refused, CheckpointError::KeyChain(LogError::Fork { sequence: 7 }));
    }
}

#[test]
fn a_new_device_takes_the_key_entries_its_enrollment_lists_and_no_others_up_to_the_head() {
    let mut s = scene_with_a_later_add();
    let head = s.log.head().unwrap();
    let enrollment = enrolled(&s.log, &s.a, head);
    let rogue = Device::new(9);
    let past_head = sign_next(&s.log, &s.b, &rogue.add(0));
    append(&mut s.log, &mut s.entries, past_head);
    let e = &s.entries;
    // Checkpoints among the listed key entries, before the last one, at it and after it.
    for position in [2, 11, 13, 14] {
        let cp = Checkpoint::build(&replay(&s, &e[..=position]), []).unwrap();
        let verified = cp.verify(&enrollment, &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]).unwrap();
        let mut log = Log::from_checkpoint(&verified);
        if position < 12 {
            // An add that the list does not hold is refused as it arrives.
            let unlisted = sign_next(&log, &s.b, &rogue.add(0));
            assert_eq!(log.accept(&unlisted), Err(LogError::Fork { sequence: position as u64 + 1 }));
        }
        // The rest of the log arrives, with an add after the enrolling device's head.
        for entry in &e[position + 1..] {
            assert_eq!(log.accept(entry), Ok(Accepted::Appended));
        }
        assert_eq!(log.device_added_at(rogue.id), Some(15));
    }
}

#[test]
fn a_log_started_with_an_enrollment_takes_no_later_checkpoint_with_other_key_entries() {
    let s = scene_with_a_later_add();
    let e = &s.entries;
    let (early, signatures) = signed_by_a_and_b(&s, 4, &[&e[0], &e[1], &e[2], &e[3]]);
    let log = Log::from_checkpoint(&early.verify(&enrolled(&s.log, &s.a, at(&e[14])), &signatures).unwrap());
    let forged_add = Entry::sign(VAULT, 7, e[6].hash(), s.b.id, &s.b.key, &Device::new(9).add(0));
    let honest = signed_by_a_and_b(&s, 14, &[&e[0], &e[1], &e[2], &e[3], &e[13]]);
    let added = signed_by_a_and_b(&s, 14, &[&e[0], &e[1], &e[2], &e[3], &forged_add, &e[13]]);
    let missing = signed_by_a_and_b(&s, 14, &[&e[0], &e[1], &e[2], &e[3]]);
    // A log started again from the same checkpoint, verified with that log, keeps the list.
    let again = Log::from_checkpoint(&early.verify_with_log(&log, &signatures).unwrap());
    for log in [&log, &again] {
        assert!(honest.0.verify_with_log(log, &honest.1).is_ok());
        for ((cp, signatures), sequence) in [(&added, 7), (&missing, 13)] {
            assert_eq!(cp.verify_with_log(log, signatures).unwrap_err(), CheckpointError::KeyChain(LogError::Fork { sequence }));
        }
    }
}

#[test]
fn an_entry_of_another_kind_that_an_enrollment_lists_is_refused_as_it_arrives() {
    let s = scene_with_a_later_add();
    let e = &s.entries;
    let (cp, signatures) = signed_by_a_and_b(&s, 4, &[&e[0], &e[1], &e[2], &e[3]]);
    // An item version, a delete, and the item version at the enrolling device's head, each listed
    // with its own hash next to the real key entries.
    for listed in [7, 9, 14] {
        let mut sequences = [0, 1, 2, 3, 13, listed];
        sequences.sort_unstable();
        let key_entries = listing(&sequences.map(|i| &e[i]));
        let enrollment = Enrollment { key_entries, ..enrolled(&s.log, &s.a, at(&e[14])) };
        let mut log = Log::from_checkpoint(&cp.verify(&enrollment, &signatures).unwrap());
        for entry in &e[5..listed] {
            assert_eq!(log.accept(entry), Ok(Accepted::Appended));
        }
        assert_eq!(log.accept(&e[listed]), Err(LogError::Fork { sequence: listed as u64 }));
        assert_eq!(log.head(), Some(at(&e[listed - 1])));
    }
}

#[test]
fn a_malformed_key_entry_list_is_refused() {
    let position = |sequence: u64| Position { sequence, hash: EntryHash([sequence as u8; 32]) };
    let most = MAX_DEVICES + 1;
    assert_eq!(KeyEntryList::new((0..).take(most).map(position)).unwrap().positions().count(), most);
    // The list stops at the first position past the limit, so an endless source ends too.
    assert_eq!(KeyEntryList::new((0..).map(position)), Err(CheckpointError::TooManyKeyEntries(most + 1)));
    for (name, sequences) in [("out of order", [0, 3, 2]), ("the same sequence twice", [0, 2, 2])] {
        assert_eq!(KeyEntryList::new(sequences.map(position)), Err(CheckpointError::KeyEntryOrder(2)), "{name}");
    }
}

#[test]
fn an_enrollment_whose_key_entry_list_is_not_the_checkpoints_is_refused() {
    let s = scene_with_a_later_add();
    let e = &s.entries;
    let (cp, signatures) = signed_by_a_and_b(&s, 11, &[&e[0], &e[1], &e[2], &e[3]]);
    let head = at(&e[14]);
    let with_list = |list: Vec<Position>| Enrollment { key_entries: KeyEntryList::new(list).unwrap(), ..enrolled(&s.log, &s.a, head) };
    let full: Vec<Position> = [0, 1, 2, 3, 13].iter().map(|&i| at(&e[i])).collect();
    let rehashed = |i: usize, sequence: u64| {
        let mut list = full.clone();
        list.truncate(i);
        list.push(Position { sequence, hash: EntryHash([5; 32]) });
        list
    };
    let fork = |sequence: u64| CheckpointError::KeyChain(LogError::Fork { sequence });
    let cases = [
        ("no entry", vec![], fork(0)),
        ("an entry left out", [&full[..1], &full[2..]].concat(), fork(1)),
        ("the entries from 3 on left out", full[..3].to_vec(), fork(3)),
        ("another hash at 3", rehashed(3, 3), fork(3)),
        ("an entry at 5 that the checkpoint does not hold", rehashed(4, 5), fork(5)),
        ("another hash at the head", rehashed(5, 14), fork(14)),
        ("an entry after the head", rehashed(5, 15), CheckpointError::KeyEntryPastHead(15)),
    ];
    for (name, list, refused) in cases {
        assert_eq!(cp.verify(&with_list(list), &signatures).unwrap_err(), refused, "{name}");
    }
    // A list that lacks the add after the checkpoint, or has another hash there, verifies the
    // checkpoint, and the log then refuses the add.
    for list in [full[..4].to_vec(), rehashed(4, 13)] {
        let mut log = Log::from_checkpoint(&cp.verify(&with_list(list), &signatures).unwrap());
        assert_eq!(log.accept(&e[12]), Ok(Accepted::Appended));
        assert_eq!(log.accept(&e[13]), Err(LogError::Fork { sequence: 13 }));
    }
    // With the add listed, no item version is taken in its place.
    let mut log = Log::from_checkpoint(&cp.verify(&with_list(full), &signatures).unwrap());
    log.accept(&e[12]).unwrap();
    let in_its_place = sign_next(&log, &s.b, &item(0x3E, b"rival"));
    assert_eq!(log.accept(&in_its_place), Err(LogError::Fork { sequence: 13 }));
}

#[test]
fn a_device_that_holds_the_log_refuses_a_checkpoint_at_an_entry_it_holds_another_hash_for() {
    let mut honest = scene();
    honest.write(X, 1, 3, &[]);
    honest.write(X, 1, 4, &[(1, 3)]);
    // A fork with b's version of X at 12, whose key entries are the ones the honest log holds.
    let mut fork = scene();
    fork.write(X, 2, 3, &[]);
    let cp = fork.checkpoint();
    assert_eq!(cp.position().sequence, 12);
    let signatures = [cp.sign(fork.a.id, &fork.a.key), cp.sign(fork.b.id, &fork.b.key)];
    assert_eq!(cp.verify_with_log(&honest.log, &signatures).unwrap_err(), CheckpointError::KeyChain(LogError::Fork { sequence: 12 }));
    // A log that has not reached 12 holds no hash there to compare.
    let at_11 = replay(&honest, &honest.entries[..12]);
    assert!(cp.verify_with_log(&at_11, &signatures).is_ok());
    // A log started from the checkpoint at 11, which a enrolled at the honest head at 12, expects
    // the honest hash there and refuses the fork.
    let base = scene().checkpoint();
    let head = Position { sequence: 12, hash: honest.entries[12].hash() };
    let base = base.verify(&enrolled(&honest.log, &honest.a, head), &[base.sign(honest.a.id, &honest.a.key), base.sign(honest.b.id, &honest.b.key)]);
    let started = Log::from_checkpoint(&base.unwrap());
    assert_eq!(started.len(), 12);
    assert_eq!(cp.verify_with_log(&started, &signatures).unwrap_err(), CheckpointError::KeyChain(LogError::Fork { sequence: 12 }));
}

#[test]
fn a_new_device_needs_the_enrolling_devices_key_and_head() {
    let s = scene();
    let cp = s.checkpoint();
    let head = cp.position();
    let signatures = [cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)];
    // The key entries add b with another key than the enrollment's, or the enrollment gives a
    // new id b's key.
    let wrong_key = Enrollment { key: s.c.key.verifying_key(), ..enrolled(&s.log, &s.b, head) };
    let b_with_c_key = [cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.c.key)];
    assert_eq!(cp.verify(&wrong_key, &b_with_c_key).unwrap_err(), CheckpointError::EnrollerKey(s.b.id));
    let other_id = Enrollment { device: DeviceId([0x55; 16]), ..enrolled(&s.log, &s.b, head) };
    let one_key_twice = [cp.sign(DeviceId([0x55; 16]), &s.b.key), cp.sign(s.b.id, &s.b.key)];
    assert_eq!(cp.verify(&other_id, &one_key_twice).unwrap_err(), CheckpointError::EnrollerKey(DeviceId([0x55; 16])));
    // Nor may the new id have b's key plus the point of order 2, (0, -1), which b can sign with. The
    // key is refused before any signature is checked.
    let mut order_two = [0xff; 32];
    order_two[0] = 0xec;
    order_two[31] = 0x7f;
    let order_two = VerifyingKey::from_bytes(&order_two).unwrap().to_edwards();
    let mixed = (s.b.key.verifying_key().to_edwards() + order_two).compress().to_bytes();
    let mixed_key = Enrollment { key: VerifyingKey::from_bytes(&mixed).unwrap(), ..other_id };
    assert_eq!(cp.verify(&mixed_key, &one_key_twice).unwrap_err(), CheckpointError::EnrollerKey(DeviceId([0x55; 16])));
    // A head at the checkpoint's sequence with another hash.
    let forked_head = Position { sequence: head.sequence, hash: EntryHash([7; 32]) };
    assert_eq!(
        cp.verify(&enrolled(&s.log, &s.b, forked_head), &signatures).unwrap_err(),
        CheckpointError::KeyChain(LogError::Fork { sequence: head.sequence })
    );
    assert!(cp.verify(&enrolled(&s.log, &s.b, head), &signatures).is_ok());

    // A device enrolled after the checkpoint vouches for it with the key the user confirmed.
    let d = Device::new(4);
    let mut later = scene();
    let add = sign_next(&later.log, &later.a, &d.add(0));
    append(&mut later.log, &mut later.entries, add);
    let at_d = enrolled(&later.log, &d, later.log.head().unwrap());
    let verified = cp.verify(&at_d, &[cp.sign(d.id, &d.key), cp.sign(s.c.id, &s.c.key)]).unwrap();
    assert_eq!(verified.signers().collect::<Vec<_>>(), vec![s.c.id, d.id]);
    assert_eq!(cp.verify(&at_d, &[cp.sign(d.id, &s.b.key), cp.sign(s.c.id, &s.c.key)]).unwrap_err(), CheckpointError::BadSignature(d.id));
    let mut log = Log::from_checkpoint(&verified);
    assert_eq!(log.accept(&later.entries[12]), Ok(Accepted::Appended));
    assert!(log.holds(later.log.head().unwrap()));
}

/// The byte form of a checkpoint at `head` with `key_entries` and no item, as a back end could
/// serve it.
fn checkpoint_bytes(head: &Entry, key_entries: &[&Entry]) -> Vec<u8> {
    with_items(head, key_entries, &[])
}

/// The byte form of a checkpoint at `head` with `key_entries` and `items`, each in the form
/// [`item_bytes`] writes.
fn with_items(head: &Entry, key_entries: &[&Entry], items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = CHECKPOINT_FORMAT_VERSION.to_be_bytes().to_vec();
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
/// entry and wrap-set hashes and a scope of all devices.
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
        out.extend_from_slice(&[1, 0]);
    }
    out
}

// These fixtures end with the target version and its two-byte all-devices scope.
fn final_all_devices_entry_hash(bytes: &[u8]) -> std::ops::Range<usize> {
    let end = bytes.len() - 2 - 32;
    end - 32..end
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
    verified_by_a_and_b(s, &Checkpoint::from_bytes(bytes).unwrap()).unwrap_err()
}

#[test]
fn key_entries_that_do_not_chain_from_the_first_device_are_refused() {
    let s = scene();
    let e = &s.entries;
    // The checkpoint at c's device add, sequence 3, verifies as a back end serves it.
    let genuine = checkpoint_bytes(&e[3], &[&e[0], &e[1], &e[2], &e[3]]);
    assert_eq!(Checkpoint::from_bytes(&genuine).unwrap(), Checkpoint::build(&replay(&s, &e[..4]), []).unwrap());
    assert!(verified_by_a_and_b(&s, &Checkpoint::from_bytes(&genuine).unwrap()).is_ok());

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
    // A current version that names a key entry with its own hash, before the checkpoint and at it.
    for (sequence, head) in [(2, &e[11]), (3, &e[3])] {
        let mut item = item_bytes(1, 0, &[(1, 1)], &[(1, 1, sequence)]);
        let hash = e[sequence as usize].hash().0;
        let field = final_all_devices_entry_hash(&item);
        item[field.clone()].copy_from_slice(&hash);
        assert_eq!(item[field], hash);
        let cp = Checkpoint::from_bytes(&with_items(head, &keys, &[item])).unwrap();
        assert_eq!(verified_by_a_and_b(&s, &cp).err(), Some(CheckpointError::KeyChain(LogError::Fork { sequence })));
    }
    // Two current versions at sequence 5 name different entry hashes.
    let mut item = item_bytes(1, 0, &[(1, 1), (2, 1)], &[(1, 1, 5), (2, 1, 5)]);
    let field = final_all_devices_entry_hash(&item);
    item[field.start] = 1;
    assert_eq!(key_chain_error(&s, &with_items(&e[11], &keys, &[item])), CheckpointError::KeyChain(LogError::Fork { sequence: 5 }));

    // Y's current version is also the checkpoint's head at sequence 8.
    let log = replay(&s, &e[..9]);
    let mut y = ItemVersions::new(Y);
    for entry in &e[7..9] {
        y.apply(&log, entry).unwrap();
    }
    let cp = Checkpoint::build(&log, [&y]).unwrap();
    let mut bytes = cp.to_bytes();
    let field = final_all_devices_entry_hash(&bytes);
    bytes[field.start] ^= 1;
    assert_eq!(key_chain_error(&s, &bytes), CheckpointError::KeyChain(LogError::Fork { sequence: 8 }));
}

#[test]
fn a_device_that_holds_the_log_refuses_a_checkpoint_whose_current_version_it_holds_another_hash_for() {
    let s = scene();
    let e = &s.entries;
    let x = item_bytes(0x0A, 0, &[(2, 2)], &[(2, 2, 5)]);
    let cp = Checkpoint::from_bytes(&with_items(&e[11], &[&e[0], &e[1], &e[2], &e[3]], &[x])).unwrap();
    let signatures = [cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)];
    // The log holds a different hash at sequence 5.
    assert_eq!(cp.verify_with_log(&replay(&s, &e[..7]), &signatures).unwrap_err(), CheckpointError::KeyChain(LogError::Fork { sequence: 5 }));
    // A log that has not reached 5 holds no hash there to compare.
    assert!(cp.verify_with_log(&replay(&s, &e[..5]), &signatures).is_ok());
    // One that holds the checkpoint's head compares 5 too, and starts no tracker of X from it.
    let fork = LogError::Fork { sequence: 5 };
    assert_eq!(cp.verify_with_log(&s.log, &signatures).unwrap_err(), CheckpointError::KeyChain(fork));
    let verified = verified_by_a_and_b(&s, &cp).unwrap();
    assert_eq!(ItemVersions::from_checkpoint(&verified, &s.log, X), Err(MergeError::CheckpointNotForLog(fork)));
}

#[test]
fn a_device_that_holds_the_log_refuses_a_checkpoint_without_one_of_its_key_entries() {
    let s = scene();
    let e = &s.entries;
    // c's add at 3 is left out.
    let cp = Checkpoint::from_bytes(&checkpoint_bytes(&e[11], &[&e[0], &e[1], &e[2]])).unwrap();
    let signatures = [cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)];
    assert_eq!(cp.verify_with_log(&s.log, &signatures).unwrap_err(), CheckpointError::KeyChain(LogError::Fork { sequence: 3 }));
    let mut behind = replay(&s, &e[..7]);
    // Nor does a new device take it, unless the enrolling device's list leaves the add out too.
    assert_eq!(verified_by_a_and_b(&s, &cp).unwrap_err(), CheckpointError::KeyChain(LogError::Fork { sequence: 3 }));
    let without_c = Enrollment { key_entries: listing(&[&e[0], &e[1], &e[2]]), ..enrolled(&s.log, &s.a, cp.position()) };
    let verified = cp.verify(&without_c, &signatures).unwrap();
    assert_eq!(behind.accept_tombstone(&e[7].tombstone(), &verified), Err(LogError::Fork { sequence: 3 }));
    // A log that has not reached the add takes the checkpoint.
    assert!(cp.verify_with_log(&replay(&s, &e[..3]), &signatures).is_ok());
}

#[test]
fn an_item_state_that_names_a_writer_outside_the_vault_is_refused() {
    let s = scene();
    let cp = s.checkpoint();
    let mut bytes = cp.to_bytes();
    // Y precedes Z, whose state has one latest counter and no current version. Y has one
    // current record: device, counter, sequence, entry hash, wrap-set hash and all-device scope.
    let y_end = bytes.len() - (16 + 8 + 1 + 16 + 8 + 1);
    let current_at = y_end - (16 + 8 + 8 + 32 + 32 + 2);
    let writer_at = current_at - 1 - 8 - 16;
    assert_eq!(&bytes[writer_at..writer_at + 16], &s.a.id.0);
    assert_eq!(&bytes[current_at..current_at + 16], &s.a.id.0);
    bytes[writer_at..writer_at + 16].copy_from_slice(&[0x77; 16]);
    bytes[current_at..current_at + 16].copy_from_slice(&[0x77; 16]);
    let changed = Checkpoint::from_bytes(&bytes).unwrap();
    assert_eq!(verified_by_a_and_b(&s, &changed).unwrap_err(), CheckpointError::UnknownWriter(DeviceId([0x77; 16])));
}

#[test]
fn a_device_behind_a_delete_takes_tombstones_only_for_the_versions_the_checkpoint_shows_deleted() {
    let s = scene();
    let cp = s.checkpoint();
    // c last synced at sequence 6; the back end now serves Y's first version (7) and Z's version
    // (10) without their bodies.
    let mut log = replay(&s, &s.entries[..7]);
    let verified = cp.verify_with_log(&log, &[cp.sign(s.a.id, &s.a.key), cp.sign(s.c.id, &s.c.key)]).unwrap();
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
    let mut at_delete = replay(&s, &s.entries[..9]);
    let later = cp.verify_with_log(&at_delete, &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]).unwrap();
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
    let rival = rival.verify_with_log(&x_log, &[rival.sign(s.a.id, &s.a.key), rival.sign(s.b.id, &s.b.key)]).unwrap();
    let mut behind = replay(&s, &s.entries[..7]);
    assert_eq!(behind.accept_tombstone(&y_first, &rival), Err(LogError::OtherCheckpoint));
}

#[test]
fn a_tombstone_needs_a_checkpoint_that_two_of_the_logs_devices_signed_over_the_entries_it_holds() {
    let s = scene();
    let e = &s.entries;
    let cp = s.checkpoint();
    let y_first = e[7].tombstone();
    let mut log = replay(&s, &e[..7]);

    // The checkpoint verified for a new device that d enrolls, where a adds d at 12: of its
    // signers c and d, only c is a device of a log at 7.
    let d = Device::new(4);
    let mut later = scene();
    let add = sign_next(&later.log, &later.a, &d.add(0));
    append(&mut later.log, &mut later.entries, add);
    let at_d = enrolled(&later.log, &d, later.log.head().unwrap());
    let for_d = cp.verify(&at_d, &[cp.sign(d.id, &d.key), cp.sign(s.c.id, &s.c.key)]).unwrap();
    assert_eq!(log.accept_tombstone(&y_first, &for_d), Err(LogError::CheckpointSigners(1)));
    assert_eq!(log.len(), 7);
    // An enrollment that gives d another key: a log that adds d with d's own key does not count
    // that signature.
    let rogue = Device::new(9);
    let forged = Enrollment { key: rogue.key.verifying_key(), ..at_d.clone() };
    let for_forged = cp.verify(&forged, &[cp.sign(d.id, &rogue.key), cp.sign(s.c.id, &s.c.key)]).unwrap();
    let mut holder = later.log.clone();
    assert_eq!(holder.accept_tombstone(&y_first, &for_forged), Err(LogError::CheckpointSigners(1)));
    assert_eq!(holder.accept_tombstone(&y_first, &for_d), Ok(Accepted::AlreadyHeld));

    // A checkpoint whose key entries put b's add of a rogue device at 5, signed by a and b and
    // verified against a log that holds entries up to 4: a log that holds X's version at 5
    // refuses it.
    let in_place_of_5 = Entry::sign(VAULT, 5, e[4].hash(), s.b.id, &s.b.key, &rogue.add(0));
    let y = item_bytes(0x0B, 8, &[(1, 2)], &[(1, 2, 8)]);
    let rewritten = Checkpoint::from_bytes(&with_items(&e[11], &[&e[0], &e[1], &e[2], &e[3], &in_place_of_5], &[y])).unwrap();
    let both = [rewritten.sign(s.a.id, &s.a.key), rewritten.sign(s.b.id, &s.b.key)];
    let elsewhere = rewritten.verify_with_log(&replay(&s, &e[..5]), &both).unwrap();
    assert_eq!(log.accept_tombstone(&y_first, &elsewhere), Err(LogError::Fork { sequence: 5 }));
    assert_eq!(log.len(), 7);

    // The same checkpoint verified for a new device that a enrolls, signed by a and b, is taken.
    let for_a = verified_by_a_and_b(&s, &cp).unwrap();
    assert_eq!(log.accept_tombstone(&y_first, &for_a), Ok(Accepted::Appended));
}

#[test]
fn a_tracker_starts_only_from_a_checkpoint_that_two_of_the_logs_devices_signed_or_that_the_log_started_from() {
    let s = scene();
    let e = &s.entries;
    // a adds d at 12; d enrolls a new device at its head.
    let d = Device::new(4);
    let mut later = scene();
    let add = sign_next(&later.log, &later.a, &d.add(0));
    append(&mut later.log, &mut later.entries, add);
    let at_d = enrolled(&later.log, &d, later.log.head().unwrap());
    let holder = later.log.clone();

    // A checkpoint at the honest head with no item, signed with c's stolen key and a rogue key
    // that a forged enrollment gives d.
    let emptied = Checkpoint::from_bytes(&checkpoint_bytes(&e[11], &[&e[0], &e[1], &e[2], &e[3]])).unwrap();
    let rogue = Device::new(9);
    let forged = Enrollment { key: rogue.key.verifying_key(), ..at_d.clone() };
    let for_forged = emptied.verify(&forged, &[emptied.sign(d.id, &rogue.key), emptied.sign(s.c.id, &s.c.key)]).unwrap();
    assert!(holder.holds(for_forged.position()));
    assert_eq!(holder.clone().accept_tombstone(&e[7].tombstone(), &for_forged), Err(LogError::CheckpointSigners(1)));
    let refused = Err(MergeError::CheckpointNotForLog(LogError::CheckpointSigners(1)));
    assert_eq!(ItemVersions::from_checkpoint(&for_forged, &holder, X), refused);

    // The honest checkpoint verified for the same new device: d is not a device of a log at the
    // checkpoint, but the log started from it takes its trackers from it.
    let cp = s.checkpoint();
    let for_d = cp.verify(&at_d, &[cp.sign(d.id, &d.key), cp.sign(s.c.id, &s.c.key)]).unwrap();
    let started = Log::from_checkpoint(&for_d);
    assert_eq!(started.device_key(d.id), None);
    let tracker = ItemVersions::from_checkpoint(&for_d, &started, X).unwrap();
    assert_eq!(tracker.current(), s.track(&s.log, X).current());
    assert_eq!(ItemVersions::from_checkpoint(&for_forged, &started, X), refused);
    // A log that holds d's add counts d's signature with d's key.
    let tracker = ItemVersions::from_checkpoint(&for_d, &holder, X).unwrap();
    assert_eq!(tracker.current(), s.track(&s.log, X).current());
}

#[test]
fn an_already_held_tombstone_binds_the_checkpoint_at_the_next_sequence() {
    let s = scene();
    let cp = s.checkpoint();
    let mut log = replay(&s, &s.entries[..11]);
    let verified = cp.verify_with_log(&log, &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]).unwrap();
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
    let mut log = replay(&s, &s.entries[..7]);
    let verified = cp.verify_with_log(&log, &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]).unwrap();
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
    let fork = fork_cp.verify_with_log(&replay(&s, &s.entries[..7]), &[fork_cp.sign(s.a.id, &s.a.key), fork_cp.sign(s.b.id, &s.b.key)]).unwrap();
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
fn a_tombstone_at_a_sequence_the_checkpoint_holds_another_hash_for_is_refused() {
    let s = scene();
    let e = &s.entries;
    let cp = s.checkpoint();
    let mut log = replay(&s, &e[..5]);
    let verified = cp.verify_with_log(&log, &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]).unwrap();
    // A version of Y at 5, below Y's delete bound, in place of b's version of X, which the
    // checkpoint holds as current at 5.
    let rival = Entry::sign(VAULT, 5, e[4].hash(), s.a.id, &s.a.key, &item(0x0B, b"rival"));
    assert_eq!(log.accept_tombstone(&rival.tombstone(), &verified), Err(LogError::Fork { sequence: 5 }));
    assert_eq!(log.len(), 5);
}

#[test]
fn a_log_past_a_checkpoint_it_holds_no_hash_for_refuses_it_and_tombstones_with_it() {
    let s = scene();
    let mut ahead = scene();
    ahead.write(X, 1, 3, &[]);
    let mut log = Log::from_checkpoint(&verified_by_a_and_b(&ahead, &ahead.checkpoint()).unwrap());
    assert_eq!(log.start(), 12);
    // A checkpoint at 11 of a chain whose delete at 11 removes Y's version at 8, which the log
    // keeps as current.
    let mut other = scene();
    other.log = replay(&other, &other.entries[..11]);
    other.entries.truncate(11);
    other.delete(Y, 1, 9);
    let cp = other.checkpoint();
    let refused = LogError::BeforeStart { sequence: 11 };
    let with_log = cp.verify_with_log(&log, &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]);
    assert_eq!(with_log.unwrap_err(), CheckpointError::KeyChain(refused));
    // Nor does it take a tombstone with the checkpoint verified for a new device.
    let verified = verified_by_a_and_b(&other, &cp).unwrap();
    assert_eq!(log.accept_tombstone(&s.entries[8].tombstone(), &verified), Err(refused));
}

#[test]
fn a_log_started_from_a_checkpoint_refuses_unrecorded_entries_before_it_and_compares_heads_after_it() {
    let s = scene();
    let cp = s.checkpoint();
    let verified = verified_by_a_and_b(&s, &cp).unwrap();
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
    let verified = cp.verify_with_log(&s.log, &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]).unwrap();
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
fn a_checkpoint_is_not_built_from_a_tracker_of_another_log() {
    let (mut s, mut fork) = (scene(), scene());
    // The two logs hold different entries at the sequence each tracker applied last.
    s.write(X, 1, 3, &[(2, 2), (3, 2)]);
    fork.write(X, 1, 3, &[(2, 2)]);
    let (own, other) = (s.track(&s.log, X), fork.track(&fork.log, X));
    assert_eq!(Checkpoint::build(&s.log, [&other]), Err(CheckpointError::TrackerOtherLog(X)));
    assert!(Checkpoint::build(&s.log, [&own]).is_ok());
}

#[test]
fn a_log_restarted_from_a_checkpoint_keeps_what_the_old_log_knew_past_it() {
    let mut s = scene();
    let early = s.checkpoint();
    s.write(X, 1, 3, &[(2, 2), (3, 2)]);
    let late = s.checkpoint();
    let signed = |s: &Scene, cp: &Checkpoint| [cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)];
    let rival = {
        let mut other = replay(&s, &s.entries[..12]);
        let entry = sign_next(&other, &s.c, &item(0x3E, b"rival"));
        append(&mut other, &mut Vec::new(), entry.clone());
        entry
    };

    // A device behind Y's delete that took a tombstone with the later checkpoint expects its hash.
    let mut behind = replay(&s, &s.entries[..7]);
    let late_verified = late.verify_with_log(&behind, &signed(&s, &late)).unwrap();
    behind.accept_tombstone(&s.entries[7].tombstone(), &late_verified).unwrap();
    // A device that holds the whole log knows its head.
    for old in [&behind, &s.log] {
        let verified = early.verify_with_log(old, &signed(&s, &early)).unwrap();
        let mut log = Log::from_checkpoint(&verified);
        assert_eq!(log.accept(&rival), Err(LogError::Fork { sequence: 12 }));
        assert_eq!(log.accept(&s.entries[12]), Ok(Accepted::Appended));
    }
    // One that knows nothing past the checkpoint takes either entry.
    let short = replay(&s, &s.entries[..12]);
    let verified = early.verify_with_log(&short, &signed(&s, &early)).unwrap();
    assert_eq!(Log::from_checkpoint(&verified).accept(&rival), Ok(Accepted::Appended));
    // One that holds several entries past it knows each of them.
    s.write(X, 1, 4, &[]);
    let verified = early.verify_with_log(&s.log, &signed(&s, &early)).unwrap();
    assert_eq!(Log::from_checkpoint(&verified).accept(&rival), Err(LogError::Fork { sequence: 12 }));
}

#[test]
fn a_tracker_does_not_start_from_a_checkpoint_before_the_logs_start() {
    let mut s = scene();
    s.write(X, 1, 3, &[]);
    let early = s.checkpoint();
    s.write(X, 2, 4, &[]);
    let late = s.checkpoint();
    let head = s.log.head().unwrap();
    let verify = |cp: &Checkpoint| cp.verify(&enrolled(&s.log, &s.a, head), &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]).unwrap();
    let (early, late) = (verify(&early), verify(&late));
    let log = Log::from_checkpoint(&late);
    // The early checkpoint's head is X's version by A, still current, so the log holds its hash.
    assert!(log.holds(early.position()));
    assert_eq!(ItemVersions::from_checkpoint(&early, &log, X), Err(MergeError::CheckpointNotInLog));
    assert!(ItemVersions::from_checkpoint(&late, &log, X).is_ok());
}

#[test]
fn a_checkpoint_of_another_vault_is_refused() {
    let s = scene();
    let cp = s.checkpoint();
    let signatures = [cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)];
    // The same devices and keys in another vault, whose enrolling device's head is later.
    let other = VaultId([0x5A; 16]);
    let head = Position { sequence: 40, hash: EntryHash([1; 32]) };
    let joining = Enrollment { vault: other, ..enrolled(&s.log, &s.a, head) };
    assert_eq!(cp.verify(&joining, &signatures).unwrap_err(), CheckpointError::OtherVault);
    let log = Log::new(other, s.a.id, s.a.key.verifying_key());
    assert_eq!(cp.verify_with_log(&log, &signatures).unwrap_err(), CheckpointError::OtherVault);
}

#[test]
fn a_head_that_conflicts_with_an_entry_the_log_has_yet_to_reach_is_a_fork() {
    let mut s = scene();
    let cp = s.checkpoint();
    s.write(X, 1, 3, &[]);
    let head = s.log.head().unwrap();
    let verified = cp.verify(&enrolled(&s.log, &s.a, head), &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]).unwrap();
    let log = Log::from_checkpoint(&verified);
    let rival = Position { hash: EntryHash([1; 32]), ..head };
    let cases = [(head, Comparison::Ahead, vec![], vec![s.b.id]), (rival, Comparison::Forked, vec![s.b.id], vec![])];
    for (position, comparison, forked, ahead) in cases {
        assert_eq!(log.compare(Some(position)), comparison);
        let mut book = HeadBook::new(VAULT);
        book.record(&log, SignedHead::sign(VAULT, s.b.id, position, 1_000, &s.b.key), 1_000).unwrap();
        let report = book.report(&log, s.c.id, None, 1_000, FRESH_HEAD_MS);
        assert_eq!((report.forked, report.ahead), (forked, ahead));
        // Neither confirms the view before the log holds the entry.
        assert!(matches!(report.view, ViewCheck::Unconfirmed { .. }));
    }
}

#[test]
fn after_a_tombstone_the_entries_the_checkpoint_holds_must_have_its_hashes() {
    let s = scene();
    let cp = s.checkpoint();
    let mut log = replay(&s, &s.entries[..7]);
    let verified = cp.verify_with_log(&log, &[cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)]).unwrap();
    log.accept_tombstone(&s.entries[7].tombstone(), &verified).unwrap();
    // The checkpoint holds Y's current version at 8.
    let rival = sign_next(&log, &s.a, &item(0x3E, b"rival"));
    assert_eq!(log.accept(&rival), Err(LogError::Fork { sequence: 8 }));
    for entry in &s.entries[8..10] {
        assert_eq!(log.accept(entry), Ok(Accepted::Appended));
    }
    // A later tombstone with the same checkpoint is taken as before.
    assert_eq!(log.accept_tombstone(&s.entries[10].tombstone(), &verified), Ok(Accepted::Appended));
}

#[test]
fn a_checkpoint_that_omits_a_pending_write_requires_in_place_replay() {
    let s = scene();
    let cp = s.checkpoint();
    let mut before = replay(&s, &s.entries[..7]);
    let signatures = [cp.sign(s.a.id, &s.a.key), cp.sign(s.b.id, &s.b.key)];
    let verified = cp.verify_with_log(&before, &signatures).unwrap();
    let compacted = Log::from_checkpoint(&verified);
    let entry = &s.entries[7];
    let draft = EntryDraft::item(Y, 1, EntryHash::ZERO, entry.body().to_vec(), 0).unwrap();
    let later = item(0x3E, b"still waiting");
    let mut outbox = Outbox::default();
    outbox.push(draft).unwrap();
    outbox.push(later.clone()).unwrap();
    let restored = Entry::from_bytes(&entry.to_bytes()).unwrap();
    outbox.stage_submission(vec![restored]).unwrap();

    assert_eq!(compacted.hash_at(7), None);
    assert_eq!(outbox.settle_submission(&compacted), Ok(SubmissionProgress::ReplayRequired(at(entry))));
    assert_eq!(outbox.submission(), std::slice::from_ref(entry));
    assert_eq!(outbox.batch(&compacted, &WrapStore::new(VAULT), s.a.id, &s.a.key, BatchLimits::default()), Err(OutboxError::SubmissionPending));
    assert_eq!(before.accept_tombstone(&entry.tombstone(), &verified), Ok(Accepted::Appended));
    assert_eq!(outbox.settle_submission(&before), Ok(SubmissionProgress::Settled { accepted: 1 }));
    assert_eq!(outbox.settle_submission(&compacted), Ok(SubmissionProgress::Idle));
    assert_eq!(outbox.drafts().collect::<Vec<_>>(), [&later]);
}

#[test]
fn the_outbox_waits_until_the_log_reaches_the_entry_it_knows_of() {
    let mut s = scene();
    let early = s.checkpoint();
    for counter in [3, 4] {
        s.write(X, 1, counter, &[]);
    }
    let head = s.log.head().unwrap();
    let signatures = [early.sign(s.a.id, &s.a.key), early.sign(s.b.id, &s.b.key)];
    let mut outbox = Outbox::default();
    outbox.push(item(0x3E, b"waiting")).unwrap();
    let send = |log: &Log| outbox.batch(log, &WrapStore::new(VAULT), s.c.id, &s.c.key, BatchLimits::default());
    let by_head = early.verify(&enrolled(&s.log, &s.a, head), &signatures).unwrap();
    let by_log = early.verify_with_log(&s.log, &signatures).unwrap();
    for verified in [by_head, by_log] {
        let mut log = Log::from_checkpoint(&verified);
        for entry in &s.entries[12..] {
            assert_eq!(send(&log), Err(OutboxError::LogBehind(head)));
            log.accept(entry).unwrap();
        }
        let batch = send(&log).unwrap();
        assert_eq!(batch[0].header().previous, head.hash);
        assert_eq!(log.accept(&batch[0]), Ok(Accepted::Appended));
    }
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
fn a_checkpoint_keeps_the_item_scope_for_deletes() {
    let mut s = scene();
    let mut tracker = s.track(&s.log, X);
    let wraps = WrapStore::new(VAULT);
    let mut queued = Outbox::default();
    queued.push(EntryDraft::delete(X, s.log.len(), 0)).unwrap();
    let current = [(X, tracker.clone())].into_iter().collect();
    let allowed_before = queued.batch_with_item_states(&s.log, &wraps, s.c.id, &s.c.key, BatchLimits::default(), &current).unwrap();
    assert_eq!(allowed_before.iter().map(|entry| entry.header().kind).collect::<Vec<_>>(), [EntryKind::Delete]);

    let context = ItemContext { vault: VAULT, item: X, counter: 3, basis: tracker.basis() };
    let scope = Scope::ThisDevice(s.a.id);
    let item_key = ItemKey::generate(&mut s.rng);
    let body = seal_wrapped(&mut s.rng, &context, Class::Settings, 1, &scope, &item_key, b"example").unwrap();
    let version = sign_next(&s.log, &s.a, &EntryDraft::item(X, 3, EntryHash([7; 32]), body, 0).unwrap());
    s.log.accept(&version).unwrap();
    tracker.apply(&s.log, &version).unwrap();
    let checkpoint = Checkpoint::build(&s.log, [&tracker]).unwrap();
    let decoded = Checkpoint::from_bytes(&checkpoint.to_bytes()).unwrap();
    let verified = verified_by_a_and_b(&s, &decoded).unwrap();
    let mut restored_log = Log::from_checkpoint(&verified);
    let mut restored = ItemVersions::from_checkpoint(&verified, &restored_log, X).unwrap();
    for (log, tracked) in [(&mut s.log, &mut tracker), (&mut restored_log, &mut restored)] {
        let before = tracked.clone();
        let current = [(X, before.clone())].into_iter().collect();
        assert_eq!(
            queued.batch_with_item_states(log, &wraps, s.c.id, &s.c.key, BatchLimits::default(), &current),
            Err(OutboxError::DeleteOutsideScope(X))
        );
        assert_eq!(queued.len(), 1);

        let context = ItemContext { vault: VAULT, item: X, counter: 4, basis: tracked.basis() };
        let body = seal_under_vault_key(&mut s.rng, &s.vault_key, &context, Class::Settings, 1, &item_key, b"example").unwrap();
        let replacement = sign_next(log, &s.c, &EntryDraft::item(X, 4, EntryHash::ZERO, body, 0).unwrap());
        log.accept(&replacement).unwrap();
        assert_eq!(tracked.apply(log, &replacement), Err(MergeError::ReplaceOutsideScope));
        assert_eq!(*tracked, before);

        let denied = sign_next(log, &s.c, &EntryDraft::delete(X, log.len(), 0));
        log.accept(&denied).unwrap();
        assert_eq!(tracked.apply(log, &denied), Err(MergeError::DeleteOutsideScope));
        assert_eq!(*tracked, before);

        let allowed = sign_next(log, &s.a, &EntryDraft::delete(X, log.len(), 0));
        log.accept(&allowed).unwrap();
        assert_eq!(tracked.apply(log, &allowed), Ok(()));
        assert!(tracked.current().is_empty());
        assert_eq!(tracked.deleted_below(), allowed.header().sequence);
    }
}

#[test]
fn tracker_refuses_scopes_with_the_wrong_writer_or_unenrolled_devices() {
    let mut s = scene();
    let mut tracker = s.track(&s.log, X);
    let before = tracker.clone();
    let later = Device::new(4);
    let unknown = Device::new(5);
    let context = ItemContext { vault: VAULT, item: X, counter: 3, basis: tracker.basis() };
    let item_key = ItemKey::generate(&mut s.rng);
    let mut versions = Vec::new();
    for scope in [Scope::ThisDevice(s.b.id), Scope::Devices([unknown.id].into()), Scope::Devices([later.id].into())] {
        let body = seal_wrapped(&mut s.rng, &context, Class::Settings, 1, &scope, &item_key, b"example").unwrap();
        let version = sign_next(&s.log, &s.a, &EntryDraft::item(X, 3, EntryHash([7; 32]), body, 0).unwrap());
        s.log.accept(&version).unwrap();
        versions.push(version);
    }
    let add = sign_next(&s.log, &s.a, &later.add(0));
    s.log.accept(&add).unwrap();

    for version in versions {
        assert_eq!(tracker.apply(&s.log, &version), Err(MergeError::InvalidScope));
        assert_eq!(tracker, before);
    }
    let body = seal_wrapped(&mut s.rng, &context, Class::Settings, 1, &Scope::Devices([later.id].into()), &item_key, b"example").unwrap();
    let version = sign_next(&s.log, &s.a, &EntryDraft::item(X, 3, EntryHash([7; 32]), body, 0).unwrap());
    s.log.accept(&version).unwrap();
    tracker.apply(&s.log, &version).unwrap();
    assert!(tracker.can_delete(&s.log, later.id));
}

#[test]
fn checkpoint_refuses_scopes_with_the_wrong_writer_or_unenrolled_devices() {
    let mut s = scene();
    let later = Device::new(4);
    let add = sign_next(&s.log, &s.a, &later.add(0));
    append(&mut s.log, &mut s.entries, add);
    let entries = &s.entries;
    let keys = [&entries[0], &entries[1], &entries[2], &entries[3], &entries[12]];
    let mut item = item_bytes(1, 0, &[(1, 1)], &[(1, 1, 4)]);
    let field = final_all_devices_entry_hash(&item);
    item[field].copy_from_slice(&entries[4].hash().0);
    item.truncate(item.len() - 2);

    for (scope_tag, member) in [(3, s.b.id), (2, Device::new(5).id), (2, later.id)] {
        let mut version = item.clone();
        version.extend_from_slice(&[scope_tag, 1]);
        version.extend_from_slice(&member.0);
        let cp = Checkpoint::from_bytes(&with_items(&entries[12], &keys, &[version])).unwrap();
        let error = verified_by_a_and_b(&s, &cp).err();
        assert_eq!(error, Some(CheckpointError::InvalidScope(VersionId { device: s.a.id, counter: 1 })));
    }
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
