//! Per-item keys and sync scopes: items under the vault key and items wrapped per device, the
//! recovery key, every check of a fetched wrap set, narrowing, epochs and the byte forms.

use std::collections::BTreeSet;

use craft_vault::{
    Access, Basis, Class, DecodeError, DeviceId, Entry, EntryDraft, EntryHash, Holder, ItemContext, ItemError, ItemId, ItemKey, Log, LogError,
    MAX_BODY, MAX_DEVICES, Opener, Protection, Recipient, Scope, UnwrapError, VaultKey, WrapRecord, WrapSecretKey, WrapStore, Writer, check_wraps,
    open_item, read_item_header, seal_under_vault_key, seal_wrapped, wrap_set_hash, wrap_to_scope,
};

use crate::support::{Device, TestRng, VAULT, append, new_log, sign_next};

const ITEM: ItemId = ItemId([0x11; 16]);

/// The class of the secret items these tests seal: one that opens without the user's presence,
/// so that the tests reach the key checks.
const SECRET: Class = Class::Secret(Access::Unattended);

/// A vault with devices `a` (the first), `b` and `c`, and a recovery key that `a` set when it
/// created the vault.
struct Vault {
    a: Device,
    b: Device,
    c: Device,
    recovery: WrapSecretKey,
    log: Log,
    entries: Vec<Entry>,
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
    Vault { a, b, c, recovery, log, entries }
}

fn devices(list: &[&Device]) -> Scope {
    Scope::Devices(list.iter().map(|d| d.id).collect())
}

fn writer<'a>(v: &'a Vault, d: &'a Device) -> Writer<'a> {
    Writer { log: &v.log, device: d.id, signing_key: &d.key, epoch: 0 }
}

/// The context of a version of `ITEM` that `a` writes with `counter`.
fn context(counter: u64) -> ItemContext {
    context_by(1, counter)
}

/// The context of a version of `ITEM` that device `by` writes with `counter`.
fn context_by(by: u8, counter: u64) -> ItemContext {
    ItemContext { vault: VAULT, item: ITEM, writer: Device::new(by).id, counter, basis: Basis::default() }
}

/// Signs and appends an item entry by `by` with `body` and the hash of `wraps`.
fn write(v: &mut Vault, by: u8, counter: u64, body: Vec<u8>, wraps: &[WrapRecord]) -> Entry {
    let device = match by {
        1 => &v.a,
        2 => &v.b,
        _ => &v.c,
    };
    let hash = if wraps.is_empty() { EntryHash::ZERO } else { wrap_set_hash(wraps) };
    let entry = sign_next(&v.log, device, &EntryDraft::item(ITEM, counter, hash, body, 0).unwrap());
    append(&mut v.log, &mut v.entries, entry.clone());
    entry
}

/// Seals `text` for `scope` by `a`, wraps it, and appends the entry.
fn write_scoped(v: &mut Vault, scope: &Scope, generation: u32, key: &ItemKey, text: &[u8]) -> (Entry, Vec<WrapRecord>) {
    let mut rng = TestRng::new(generation as u8);
    let body = seal_wrapped(&mut rng, &context(1), SECRET, generation, scope, key, text).unwrap();
    let wraps = wrap_to_scope(&mut rng, &writer(v, &v.a), ITEM, generation, scope, key).unwrap();
    let entry = write(v, 1, 1, body, &wraps);
    (entry, wraps)
}

fn opener<'a>(log: &'a Log, holder: Holder<'a>) -> Opener<'a> {
    Opener { log, holder, vault_key: None, min_epoch: 0 }
}

fn open_as(v: &Vault, d: &Device, entry: &Entry, wraps: &[WrapRecord]) -> Result<Vec<u8>, ItemError> {
    open_item(&opener(&v.log, Holder::Device(d.id, &d.wrap)), entry, wraps).map(|o| o.plaintext.to_vec())
}

#[test]
fn an_item_under_the_vault_key_opens_with_the_vault_key_only() {
    let mut v = vault();
    let vault_key = VaultKey::from_bytes(&[0x77; 32]);
    let key = ItemKey::generate(&mut TestRng::new(1));
    let body = seal_under_vault_key(&mut TestRng::new(2), &vault_key, &context_by(2, 1), Class::Settings, 0, &key, b"theme = dark").unwrap();
    let entry = write(&mut v, 2, 1, body, &[]);

    let with_key = Opener { log: &v.log, holder: Holder::Device(v.c.id, &v.c.wrap), vault_key: Some(&vault_key), min_epoch: 0 };
    let opened = open_item(&with_key, &entry, &[]).unwrap();
    assert_eq!(&opened.plaintext[..], b"theme = dark");
    assert_eq!(opened.header.protection, Protection::VaultKey);
    assert_eq!(opened.header.scope, Scope::AllDevices);
    assert_eq!(opened.header.class, Class::Settings);

    assert_eq!(open_as(&v, &v.c, &entry, &[]).unwrap_err(), ItemError::NoVaultKey);
    let other = VaultKey::from_bytes(&[0x78; 32]);
    let wrong = Opener { vault_key: Some(&other), ..with_key };
    assert_eq!(open_item(&wrong, &entry, &[]).unwrap_err(), ItemError::Open);

    // The same body in c's entry with the same counter, as c's version of the item.
    let copied = write(&mut v, 3, 1, entry.body().to_vec(), &[]);
    let with_key = Opener { log: &v.log, holder: Holder::Device(v.c.id, &v.c.wrap), vault_key: Some(&vault_key), min_epoch: 0 };
    assert_eq!(open_item(&with_key, &copied, &[]).unwrap_err(), ItemError::Open);
}

#[test]
fn a_generated_vault_key_can_be_kept_and_restored() {
    let mut v = vault();
    let generated = VaultKey::generate(&mut TestRng::new(4));
    let key = ItemKey::generate(&mut TestRng::new(1));
    let body = seal_under_vault_key(&mut TestRng::new(2), &generated, &context(1), Class::Settings, 0, &key, b"kept").unwrap();
    let entry = write(&mut v, 1, 1, body, &[]);
    let restored = VaultKey::from_bytes(&generated.to_bytes());
    drop(generated);
    let with_restored = Opener { log: &v.log, holder: Holder::Device(v.a.id, &v.a.wrap), vault_key: Some(&restored), min_epoch: 0 };
    assert_eq!(&open_item(&with_restored, &entry, &[]).unwrap().plaintext[..], b"kept");
}

#[test]
fn a_scoped_item_opens_on_its_devices_and_with_the_recovery_key_and_nowhere_else() {
    let mut v = vault();
    let key = ItemKey::generate(&mut TestRng::new(1));
    let scope = devices(&[&v.a, &v.b]);
    let (entry, wraps) = write_scoped(&mut v, &scope, 0, &key, b"token");
    assert_eq!(wraps.len(), 3);

    assert_eq!(open_as(&v, &v.a, &entry, &wraps).unwrap(), b"token");
    assert_eq!(open_as(&v, &v.b, &entry, &wraps).unwrap(), b"token");
    assert_eq!(open_item(&opener(&v.log, Holder::Recovery(&v.recovery)), &entry, &wraps).unwrap().plaintext.to_vec(), b"token");
    assert_eq!(open_as(&v, &v.c, &entry, &wraps).unwrap_err(), ItemError::NotARecipient);
    // A device's key pair opens only its own wrap, even when it names another device.
    assert_eq!(open_item(&opener(&v.log, Holder::Device(v.a.id, &v.c.wrap)), &entry, &wraps).unwrap_err(), ItemError::Unwrap(UnwrapError::WrongKey));
}

#[test]
fn an_item_scoped_to_this_device_has_no_recovery_wrap() {
    let mut v = vault();
    let key = ItemKey::generate(&mut TestRng::new(1));
    let scope = Scope::ThisDevice(v.a.id);
    assert!(!scope.leaves_device());
    let (entry, wraps) = write_scoped(&mut v, &scope, 0, &key, b"login");
    assert_eq!(wraps.iter().map(WrapRecord::recipient).collect::<Vec<_>>(), [Recipient::Device(v.a.id)]);
    assert_eq!(open_as(&v, &v.a, &entry, &wraps).unwrap(), b"login");
    assert_eq!(open_item(&opener(&v.log, Holder::Recovery(&v.recovery)), &entry, &wraps).unwrap_err(), ItemError::NotARecipient);

    // Only the device that writes the item can scope it to itself.
    let for_b = Scope::ThisDevice(v.b.id);
    assert_eq!(wrap_to_scope(&mut TestRng::new(2), &writer(&v, &v.a), ITEM, 0, &for_b, &key).unwrap_err(), ItemError::NotTheWritingDevice);
    let to_b: Vec<WrapRecord> = wraps_for(&v, &devices(&[&v.b]), 0).into_iter().filter(|w| w.recipient() != Recipient::Recovery).collect();
    let (entry, wraps) = mismatched(&mut v, &for_b, to_b);
    assert_eq!(open_as(&v, &v.b, &entry, &wraps).unwrap_err(), ItemError::NotTheWritingDevice);
}

#[test]
fn all_devices_wraps_to_every_device_and_a_later_device_is_not_required() {
    let mut v = vault();
    let key = ItemKey::generate(&mut TestRng::new(1));
    let (entry, wraps) = write_scoped(&mut v, &Scope::AllDevices, 0, &key, b"provider");
    assert_eq!(wraps.len(), 4);
    let d = Device::new(4);
    let add = sign_next(&v.log, &v.a, &d.add(0));
    append(&mut v.log, &mut v.entries, add);
    assert!(check_wraps(&v.log, &entry, &wraps).is_ok());
    assert_eq!(open_as(&v, &d, &entry, &wraps).unwrap_err(), ItemError::NotARecipient);
}

#[test]
fn wraps_go_only_to_keys_from_verified_device_adds() {
    let mut v = vault();
    let stranger = Device::new(9);
    // A device add that no device in the vault signed is refused, so its key is never a target.
    let self_add = sign_next(&v.log, &stranger, &stranger.add(0));
    assert_eq!(v.log.accept(&self_add), Err(LogError::UnknownDevice(stranger.id)));
    let key = ItemKey::generate(&mut TestRng::new(1));
    let wraps = wrap_to_scope(&mut TestRng::new(2), &writer(&v, &v.a), ITEM, 0, &Scope::AllDevices, &key).unwrap();
    assert!(wraps.iter().all(|w| w.recipient() != Recipient::Device(stranger.id)));
    assert_eq!(
        wrap_to_scope(&mut TestRng::new(2), &writer(&v, &v.a), ITEM, 0, &devices(&[&v.a, &stranger]), &key).unwrap_err(),
        ItemError::UnknownDevice(stranger.id)
    );
    // A writer whose key is not the one the log holds for it cannot sign wraps.
    let forged = Writer { log: &v.log, device: v.a.id, signing_key: &v.b.key, epoch: 0 };
    assert_eq!(wrap_to_scope(&mut TestRng::new(2), &forged, ITEM, 0, &Scope::AllDevices, &key).unwrap_err(), ItemError::UnknownDevice(v.a.id));
}

#[test]
fn a_wrap_set_that_differs_from_the_committed_one_is_refused() {
    let mut v = vault();
    let key = ItemKey::generate(&mut TestRng::new(1));
    let scope = devices(&[&v.a, &v.b]);
    let (entry, wraps) = write_scoped(&mut v, &scope, 0, &key, b"token");
    let extra = wrap_to_scope(&mut TestRng::new(5), &writer(&v, &v.a), ITEM, 0, &devices(&[&v.c]), &key).unwrap();

    let mut added = wraps.clone();
    added.push(extra[0].clone());
    assert_eq!(open_as(&v, &v.c, &entry, &added).unwrap_err(), ItemError::WrapSetMismatch);
    assert_eq!(open_as(&v, &v.a, &entry, &wraps[..2]).unwrap_err(), ItemError::WrapSetMismatch);
    let mut swapped = wraps.clone();
    swapped[1] = wrap_to_scope(&mut TestRng::new(6), &writer(&v, &v.a), ITEM, 0, &scope, &key).unwrap()[1].clone();
    assert_eq!(open_as(&v, &v.b, &entry, &swapped).unwrap_err(), ItemError::WrapSetMismatch);
    // The hash does not depend on the order the records arrive in.
    let mut reversed = wraps.clone();
    reversed.reverse();
    assert_eq!(open_as(&v, &v.b, &entry, &reversed).unwrap(), b"token");
}

#[test]
fn an_item_under_the_vault_key_with_wraps_is_refused() {
    let mut v = vault();
    let vault_key = VaultKey::from_bytes(&[0x77; 32]);
    let key = ItemKey::generate(&mut TestRng::new(1));
    let body = seal_under_vault_key(&mut TestRng::new(2), &vault_key, &context(1), Class::Settings, 0, &key, b"x").unwrap();
    let wraps = wrap_to_scope(&mut TestRng::new(3), &writer(&v, &v.a), ITEM, 0, &Scope::AllDevices, &key).unwrap();
    let entry = write(&mut v, 1, 1, body, &wraps);
    assert_eq!(check_wraps(&v.log, &entry, &wraps).unwrap_err(), ItemError::WrapSetMismatch);
    assert_eq!(check_wraps(&v.log, &entry, &[]).unwrap_err(), ItemError::WrapSetMismatch);
}

/// A body sealed for `body_scope` committed with wraps made for `wrap_scope`, as a writer that
/// gets its scope wrong would.
fn mismatched(v: &mut Vault, body_scope: &Scope, wraps: Vec<WrapRecord>) -> (Entry, Vec<WrapRecord>) {
    let key = ItemKey::generate(&mut TestRng::new(1));
    let body = seal_wrapped(&mut TestRng::new(2), &context(1), SECRET, 0, body_scope, &key, b"x").unwrap();
    let entry = write(v, 1, 1, body, &wraps);
    (entry, wraps)
}

fn wraps_for(v: &Vault, scope: &Scope, generation: u32) -> Vec<WrapRecord> {
    let key = ItemKey::generate(&mut TestRng::new(1));
    wrap_to_scope(&mut TestRng::new(9), &writer(v, &v.a), ITEM, generation, scope, &key).unwrap()
}

#[test]
fn wraps_outside_the_scope_or_missing_from_it_are_refused() {
    let mut v = vault();
    let (a_only, a_and_b, this_a) = (devices(&[&v.a]), devices(&[&v.a, &v.b]), Scope::ThisDevice(v.a.id));
    let wide = wraps_for(&v, &a_and_b, 0);
    let (entry, wraps) = mismatched(&mut v, &a_only, wide);
    assert_eq!(check_wraps(&v.log, &entry, &wraps).unwrap_err(), ItemError::RecipientOutsideScope);

    let narrow = wraps_for(&v, &a_only, 0);
    let (entry, wraps) = mismatched(&mut v, &a_and_b, narrow);
    assert_eq!(check_wraps(&v.log, &entry, &wraps).unwrap_err(), ItemError::RecipientMissing(Recipient::Device(v.b.id)));

    let no_recovery: Vec<WrapRecord> = wraps_for(&v, &a_and_b, 0).into_iter().filter(|w| w.recipient() != Recipient::Recovery).collect();
    let (entry, wraps) = mismatched(&mut v, &a_and_b, no_recovery);
    assert_eq!(check_wraps(&v.log, &entry, &wraps).unwrap_err(), ItemError::RecipientMissing(Recipient::Recovery));

    let with_recovery = wraps_for(&v, &a_only, 0);
    let (entry, wraps) = mismatched(&mut v, &this_a, with_recovery);
    assert_eq!(check_wraps(&v.log, &entry, &wraps).unwrap_err(), ItemError::RecipientOutsideScope);

    let short_of_all = wraps_for(&v, &a_and_b, 0);
    let (entry, wraps) = mismatched(&mut v, &Scope::AllDevices, short_of_all);
    assert_eq!(check_wraps(&v.log, &entry, &wraps).unwrap_err(), ItemError::RecipientMissing(Recipient::Device(v.c.id)));
}

#[test]
fn a_wrap_for_another_generation_a_bad_signature_or_a_repeated_recipient_is_refused() {
    let mut v = vault();
    let scope = devices(&[&v.a]);
    let other_generation = wraps_for(&v, &scope, 1);
    let (entry, wraps) = mismatched(&mut v, &scope, other_generation);
    assert_eq!(check_wraps(&v.log, &entry, &wraps).unwrap_err(), ItemError::WrapNotForEntry);

    let mut signed = wraps_for(&v, &scope, 0);
    let mut bytes = signed[0].to_bytes();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    signed[0] = WrapRecord::from_bytes(&bytes).unwrap();
    let (entry, wraps) = mismatched(&mut v, &scope, signed);
    assert_eq!(check_wraps(&v.log, &entry, &wraps).unwrap_err(), ItemError::BadWrapSignature);

    let mut twice = wraps_for(&v, &scope, 0);
    let again = wrap_to_scope(&mut TestRng::new(4), &writer(&v, &v.a), ITEM, 0, &scope, &ItemKey::generate(&mut TestRng::new(1))).unwrap();
    twice.push(again[0].clone());
    let (entry, wraps) = mismatched(&mut v, &scope, twice);
    assert_eq!(check_wraps(&v.log, &entry, &wraps).unwrap_err(), ItemError::DuplicateRecipient);
}

#[test]
fn wraps_written_by_another_device_than_the_entrys_are_refused() {
    let mut v = vault();
    let scope = devices(&[&v.a]);
    let key = ItemKey::generate(&mut TestRng::new(1));
    let by_b = wrap_to_scope(&mut TestRng::new(9), &writer(&v, &v.b), ITEM, 0, &scope, &key).unwrap();
    let (entry, wraps) = mismatched(&mut v, &scope, by_b);
    assert_eq!(check_wraps(&v.log, &entry, &wraps).unwrap_err(), ItemError::WrapNotForEntry);
}

#[test]
fn an_entry_the_log_does_not_hold_is_not_opened() {
    let v = vault();
    let key = ItemKey::generate(&mut TestRng::new(1));
    let body = seal_wrapped(&mut TestRng::new(2), &context(1), SECRET, 0, &Scope::ThisDevice(v.a.id), &key, b"x").unwrap();
    let wraps = wrap_to_scope(&mut TestRng::new(3), &writer(&v, &v.a), ITEM, 0, &Scope::ThisDevice(v.a.id), &key).unwrap();
    let entry = sign_next(&v.log, &v.a, &EntryDraft::item(ITEM, 1, wrap_set_hash(&wraps), body, 0).unwrap());
    assert_eq!(open_as(&v, &v.a, &entry, &wraps).unwrap_err(), ItemError::NotInLog);
    let add = v.entries[1].clone();
    assert_eq!(open_as(&v, &v.a, &add, &[]).unwrap_err(), ItemError::NotAnItem);
}

#[test]
fn content_sealed_for_one_version_or_class_does_not_open_as_another() {
    let mut v = vault();
    let key = ItemKey::generate(&mut TestRng::new(1));
    let scope = Scope::ThisDevice(v.a.id);
    let body = seal_wrapped(&mut TestRng::new(2), &context(1), SECRET, 0, &scope, &key, b"secret").unwrap();
    let wraps = wrap_to_scope(&mut TestRng::new(3), &writer(&v, &v.a), ITEM, 0, &scope, &key).unwrap();
    // The same body under a later Lamport counter.
    let moved = write(&mut v, 1, 2, body.clone(), &wraps);
    assert_eq!(open_as(&v, &v.a, &moved, &wraps).unwrap_err(), ItemError::Open);
    // The class changed from secret to settings: the class byte, without the access rule.
    let mut settings = body;
    settings[2] = 1;
    settings.drain(3..8);
    assert_eq!(read_item_header(&settings).unwrap().class, Class::Settings);
    let relabeled = write(&mut v, 1, 1, settings, &wraps);
    assert_eq!(open_as(&v, &v.a, &relabeled, &wraps).unwrap_err(), ItemError::Open);
}

#[test]
fn two_seals_of_the_same_content_share_no_nonce() {
    let key = ItemKey::generate(&mut TestRng::new(1));
    let mut rng = TestRng::new(2);
    let one = seal_wrapped(&mut rng, &context(1), SECRET, 0, &Scope::AllDevices, &key, b"same").unwrap();
    let two = seal_wrapped(&mut rng, &context(1), SECRET, 0, &Scope::AllDevices, &key, b"same").unwrap();
    let header = 2 + 6 + 1 + 4 + 2 + 1;
    assert_eq!(one[..header], two[..header]);
    assert_ne!(one[header..header + 24], two[header..header + 24]);
    assert_ne!(one[header + 24..], two[header + 24..]);
}

#[test]
fn narrowing_starts_a_generation_the_removed_device_cannot_open() {
    let mut v = vault();
    let mut store = WrapStore::new(VAULT);
    let wide = devices(&[&v.a, &v.b, &v.c]);
    let first_key = ItemKey::generate(&mut TestRng::new(1));
    let (first, first_wraps) = write_scoped(&mut v, &wide, 0, &first_key, b"v1");
    let first_set = store.insert(ITEM, first_wraps).unwrap();
    assert_eq!(first_set, first.header().wrap_set);
    assert_eq!(open_as(&v, &v.c, &first, store.wraps(ITEM, first_set)).unwrap(), b"v1");

    // A later version of the same generation, wrapped again, keeps its own set beside the first.
    let mut rng = TestRng::new(7);
    let body = seal_wrapped(&mut rng, &context(2), SECRET, 0, &wide, &first_key, b"v1.1").unwrap();
    let wraps = wrap_to_scope(&mut rng, &writer(&v, &v.a), ITEM, 0, &wide, &first_key).unwrap();
    let update = write(&mut v, 1, 2, body, &wraps);
    let update_set = store.insert(ITEM, wraps).unwrap();
    assert_ne!(update_set, first_set);
    assert_eq!(open_as(&v, &v.b, &update, store.wraps(ITEM, update_set)).unwrap(), b"v1.1");
    assert_eq!(open_as(&v, &v.b, &first, store.wraps(ITEM, first_set)).unwrap(), b"v1");

    let narrow = devices(&[&v.a, &v.b]);
    assert_eq!(wide.removed_by(&narrow, &v.log), BTreeSet::from([Recipient::Device(v.c.id)]));
    let second_key = ItemKey::generate(&mut TestRng::new(2));
    let (second, second_wraps) = write_scoped(&mut v, &narrow, 1, &second_key, b"v2");
    let second_set = store.insert(ITEM, second_wraps).unwrap();
    assert_eq!(store.remove_recipient(ITEM, Recipient::Device(v.c.id)), 2);
    assert_eq!(open_as(&v, &v.c, &second, store.wraps(ITEM, second_set)).unwrap_err(), ItemError::NotARecipient);
    assert_eq!(open_as(&v, &v.b, &second, store.wraps(ITEM, second_set)).unwrap(), b"v2");
    // The first generation's sets held the removed device's wraps, so the store deleted them
    // whole and no longer serves them to anyone.
    assert!(store.wraps(ITEM, first_set).is_empty() && store.wraps(ITEM, update_set).is_empty());
    assert_eq!(open_as(&v, &v.a, &first, store.wraps(ITEM, first_set)).unwrap_err(), ItemError::WrapSetMismatch);
    assert_eq!(open_as(&v, &v.a, &update, store.wraps(ITEM, update_set)).unwrap_err(), ItemError::WrapSetMismatch);
    assert_eq!(store.len(), 3);
    let second_copy = store.wraps(ITEM, second_set).to_vec();
    assert_eq!(store.remove_item(ITEM), 3);
    assert!(store.is_empty());
    assert!(store.wraps(ITEM, second_set).is_empty());
    // The second generation's set lost no record to the narrowing; deleting the item still keeps
    // a copy of it from coming back.
    assert_eq!(store.insert(ITEM, second_copy), Err(ItemError::WrapSetRemoved));
}

#[test]
fn removing_a_deleted_versions_set_leaves_the_others_and_refuses_a_copy() {
    let mut v = vault();
    let mut store = WrapStore::new(VAULT);
    let scope = devices(&[&v.a, &v.b]);
    let key = ItemKey::generate(&mut TestRng::new(1));
    // The two generations take their randomness from different seeds, so the sets differ.
    let (_, first_wraps) = write_scoped(&mut v, &scope, 0, &key, b"v1");
    let (second, second_wraps) = write_scoped(&mut v, &scope, 1, &key, b"v2");
    let first_set = store.insert(ITEM, first_wraps.clone()).unwrap();
    let second_set = store.insert(ITEM, second_wraps).unwrap();
    assert_eq!(store.len(), 6);

    assert_eq!(store.remove_set(ITEM, first_set), 3);
    assert_eq!(store.remove_set(ITEM, first_set), 0);
    assert!(store.wraps(ITEM, first_set).is_empty());
    assert_eq!(store.len(), 3);
    assert_eq!(open_as(&v, &v.b, &second, store.wraps(ITEM, second_set)).unwrap(), b"v2");
    assert_eq!(store.insert(ITEM, first_wraps.clone()), Err(ItemError::WrapSetRemoved));

    // A store that never held the set refuses it too, and the zero hash of a version under the
    // vault key names no set.
    let mut late = WrapStore::new(VAULT);
    assert_eq!(late.remove_set(ITEM, EntryHash::ZERO), 0);
    assert_eq!(late.removed_sets().count(), 0);
    assert_eq!(late.remove_set(ITEM, first_set), 0);
    assert_eq!(late.removed_sets().collect::<Vec<_>>(), [(ITEM, first_set)]);
    assert_eq!(late.insert(ITEM, first_wraps), Err(ItemError::WrapSetRemoved));
}

#[test]
fn narrowing_to_one_device_removes_the_recovery_keys_wraps() {
    let mut v = vault();
    let mut store = WrapStore::new(VAULT);
    let narrow = Scope::ThisDevice(v.a.id);
    let wide = devices(&[&v.a]);
    let (entry, wraps) = write_scoped(&mut v, &wide, 0, &ItemKey::generate(&mut TestRng::new(1)), b"v1");
    let set = store.insert(ITEM, wraps).unwrap();
    let recovery = opener(&v.log, Holder::Recovery(&v.recovery));
    assert!(open_item(&recovery, &entry, store.wraps(ITEM, set)).is_ok());

    let removed = wide.removed_by(&narrow, &v.log);
    assert_eq!(removed, BTreeSet::from([Recipient::Recovery]));
    for recipient in removed {
        store.remove_recipient(ITEM, recipient);
    }
    assert_eq!(open_item(&recovery, &entry, store.wraps(ITEM, set)).unwrap_err(), ItemError::WrapSetMismatch);

    let others = BTreeSet::from([Recipient::Device(v.b.id), Recipient::Device(v.c.id), Recipient::Recovery]);
    assert_eq!(Scope::AllDevices.removed_by(&narrow, &v.log), others);
    assert!(narrow.removed_by(&narrow, &v.log).is_empty());
}

#[test]
fn a_set_copied_before_a_removal_does_not_restore_the_removed_access() {
    let mut v = vault();
    let mut store = WrapStore::new(VAULT);
    let wide = devices(&[&v.a, &v.b, &v.c]);
    let key = ItemKey::generate(&mut TestRng::new(1));
    let (entry, wraps) = write_scoped(&mut v, &wide, 0, &key, b"v1");
    let set = store.insert(ITEM, wraps).unwrap();
    let copy = store.wraps(ITEM, set).to_vec();
    assert_eq!(store.remove_recipient(ITEM, Recipient::Device(v.c.id)), 1);
    assert_eq!(store.insert(ITEM, copy.clone()), Err(ItemError::WrapSetRemoved));
    assert!(store.wraps(ITEM, set).iter().all(|w| w.recipient() != Recipient::Device(v.c.id)));
    assert!(open_as(&v, &v.c, &entry, store.wraps(ITEM, set)).is_err());
    assert!(store.is_empty());
    assert_eq!(store.remove_item(ITEM), 0);
    assert_eq!(store.insert(ITEM, copy.clone()), Err(ItemError::WrapSetRemoved));
    assert!(store.wraps(ITEM, set).is_empty());

    // A store rebuilt after a restart takes the saved markers, and refuses the copy too.
    let saved: Vec<(ItemId, EntryHash)> = store.removed_sets().collect();
    assert_eq!(saved, [(ITEM, set)]);
    let mut rebuilt = WrapStore::new(VAULT);
    for (item, hash) in &saved {
        assert_eq!(rebuilt.restore_removed(*item, *hash), 0);
    }
    assert_eq!(rebuilt.insert(ITEM, copy.clone()), Err(ItemError::WrapSetRemoved));
    // A marker restored after the set was loaded deletes the set.
    let mut loaded_first = WrapStore::new(VAULT);
    assert_eq!(loaded_first.insert(ITEM, copy), Ok(set));
    assert_eq!(loaded_first.restore_removed(ITEM, set), 4);
    assert!(loaded_first.wraps(ITEM, set).is_empty());
}

#[test]
fn a_store_keeps_only_its_own_vaults_records() {
    let mut v = vault();
    let mut store = WrapStore::new(VAULT);
    assert_eq!(store.vault(), VAULT);
    let scope = devices(&[&v.a, &v.b]);
    let key = ItemKey::generate(&mut TestRng::new(1));
    let (_, wraps) = write_scoped(&mut v, &scope, 0, &key, b"v1");
    // The same records moved to another vault that has an item with the same id.
    let foreign: Vec<WrapRecord> = wraps
        .iter()
        .map(|w| {
            let mut bytes = w.to_bytes();
            bytes[2..18].fill(0x5A);
            WrapRecord::from_bytes(&bytes).unwrap()
        })
        .collect();
    assert_eq!(store.insert(ITEM, foreign), Err(ItemError::WrapNotForEntry));
    assert!(store.is_empty());
    // Records of another item, kept under this one, are refused too.
    assert_eq!(store.insert(ItemId([0x22; 16]), wraps.clone()), Err(ItemError::WrapNotForEntry));
    let own_set = store.insert(ITEM, wraps).unwrap();
    assert_eq!(store.len(), 3);
    assert_eq!(store.wraps(ITEM, own_set).len(), 3);
}

#[test]
fn a_wrap_from_an_epoch_before_the_accepted_one_is_refused() {
    let mut v = vault();
    let key = ItemKey::generate(&mut TestRng::new(1));
    let scope = Scope::ThisDevice(v.a.id);
    let body = seal_wrapped(&mut TestRng::new(2), &context(1), SECRET, 0, &scope, &key, b"x").unwrap();
    let old = Writer { epoch: 1, ..writer(&v, &v.a) };
    let wraps = wrap_to_scope(&mut TestRng::new(3), &old, ITEM, 0, &scope, &key).unwrap();
    let entry = write(&mut v, 1, 1, body, &wraps);
    let late = Opener { min_epoch: 2, ..opener(&v.log, Holder::Device(v.a.id, &v.a.wrap)) };
    assert_eq!(open_item(&late, &entry, &wraps).unwrap_err(), ItemError::Unwrap(UnwrapError::StaleEpoch { epoch: 1, min_epoch: 2 }));
}

#[test]
fn the_recovery_key_comes_only_from_a_verified_entry_and_is_required_to_leave_the_device() {
    let a = Device::new(1);
    let b = Device::new(2);
    let (mut log, mut entries) = new_log(&a);
    let key = ItemKey::generate(&mut TestRng::new(1));
    let w = Writer { log: &log, device: a.id, signing_key: &a.key, epoch: 0 };
    assert_eq!(wrap_to_scope(&mut TestRng::new(2), &w, ITEM, 0, &Scope::AllDevices, &key).unwrap_err(), ItemError::NoRecoveryKey);
    assert!(wrap_to_scope(&mut TestRng::new(2), &w, ITEM, 0, &Scope::ThisDevice(a.id), &key).is_ok());

    // A device's own wrap key cannot also be the recovery key, and a malformed one is refused.
    let reused = sign_next(&log, &a, &EntryDraft::recovery_key(a.wrap.public_key(), 0));
    assert_eq!(log.accept(&reused), Err(LogError::KeyAlreadyAdded));
    let mut bytes = EntryDraft::recovery_key(b.wrap.public_key(), 0).to_bytes();
    let len = bytes.len();
    bytes[len - 1216..len - 64].fill(0xFF);
    let malformed = sign_next(&log, &a, &EntryDraft::from_bytes(&bytes).unwrap());
    assert_eq!(log.accept(&malformed), Err(LogError::BadRecoveryKey));
    // An item, a counter or a wrap set on a recovery-key entry is refused (draft offsets as in
    // the device-add test).
    for (name, at) in [("item", 12), ("counter", 35), ("wrap set", 36)] {
        let mut bytes = EntryDraft::recovery_key(b.wrap.public_key(), 0).to_bytes();
        bytes[at] = 1;
        let entry = sign_next(&log, &a, &EntryDraft::from_bytes(&bytes).unwrap());
        assert_eq!(log.accept(&entry), Err(LogError::BadRecoveryKey), "{name}");
    }
    let stranger = Device::new(9);
    let unsigned = sign_next(&log, &stranger, &EntryDraft::recovery_key(stranger.wrap.public_key(), 0));
    assert_eq!(log.accept(&unsigned), Err(LogError::UnknownDevice(stranger.id)));
    assert!(log.recovery_key().is_none());

    let recovery = WrapSecretKey::from_seed(&[0xEE; 32]);
    let set = sign_next(&log, &a, &EntryDraft::recovery_key(recovery.public_key(), 0));
    append(&mut log, &mut entries, set);
    assert_eq!(log.recovery_key(), Some(recovery.public_key()));
    // A device whose wrap key is the recovery key is refused.
    let clash = sign_next(&log, &a, &EntryDraft::device_add(b.id, &b.key.verifying_key(), recovery.public_key(), 0));
    assert_eq!(log.accept(&clash), Err(LogError::KeyAlreadyAdded));
}

#[test]
fn the_recovery_key_is_set_only_when_the_vault_is_created() {
    let mut v = vault();
    // No device, the first included, can set or replace it after the vault's second entry.
    for (by, seed) in [(&v.a, 0xA1), (&v.b, 0xB2), (&v.c, 0xC3)] {
        let later = WrapSecretKey::from_seed(&[seed; 32]);
        let take = sign_next(&v.log, by, &EntryDraft::recovery_key(later.public_key(), 0));
        assert_eq!(v.log.accept(&take), Err(LogError::RecoveryKeyNotAtCreation));
    }
    let again = sign_next(&v.log, &v.a, &EntryDraft::recovery_key(v.recovery.public_key(), 0));
    assert_eq!(v.log.accept(&again), Err(LogError::RecoveryKeyNotAtCreation));
    assert_eq!(v.log.recovery_key(), Some(v.recovery.public_key()));

    // A vault created without one cannot get one once another entry follows the first.
    let (a, b) = (Device::new(1), Device::new(2));
    let (mut log, mut entries) = new_log(&a);
    let add = sign_next(&log, &a, &b.add(0));
    append(&mut log, &mut entries, add);
    let late = sign_next(&log, &a, &EntryDraft::recovery_key(v.recovery.public_key(), 0));
    assert_eq!(log.accept(&late), Err(LogError::RecoveryKeyNotAtCreation));
    assert!(log.recovery_key().is_none());
}

#[test]
fn a_device_outside_a_scope_cannot_set_a_recovery_key_to_receive_its_item_keys() {
    let mut v = vault();
    let key = ItemKey::generate(&mut TestRng::new(1));
    // `a`, the first device, is outside a scope of `b` and `c`, written by `b`; `c` is outside a
    // scope of `a` and `b`, written by `a`. Each outsider makes a key pair it holds the private
    // half of and tries to set it as the recovery key. `Device::new(n)` is the vault's device n.
    for (generation, outside, by, seed) in [(0u32, 1u8, 2u8, 0xA1u8), (1, 3, 1, 0xC3)] {
        let (outsider, writing) = (Device::new(outside), Device::new(by));
        let scope = Scope::Devices([1u8, 2, 3].into_iter().filter(|&n| n != outside).map(|n| DeviceId([n; 16])).collect());
        let held = WrapSecretKey::from_seed(&[seed; 32]);
        let take = sign_next(&v.log, &outsider, &EntryDraft::recovery_key(held.public_key(), 0));
        assert_eq!(v.log.accept(&take), Err(LogError::RecoveryKeyNotAtCreation));
        assert_eq!(v.log.recovery_key(), Some(v.recovery.public_key()));

        let mut rng = TestRng::new(seed);
        let body = seal_wrapped(&mut rng, &context_by(by, 1), SECRET, generation, &scope, &key, b"token").unwrap();
        let wraps = wrap_to_scope(&mut rng, &writer(&v, &writing), ITEM, generation, &scope, &key).unwrap();
        let entry = write(&mut v, by, 1, body, &wraps);
        assert_eq!(open_item(&opener(&v.log, Holder::Recovery(&held)), &entry, &wraps).unwrap_err(), ItemError::Unwrap(UnwrapError::WrongKey));
        assert_eq!(open_item(&opener(&v.log, Holder::Device(outsider.id, &outsider.wrap)), &entry, &wraps).unwrap_err(), ItemError::NotARecipient);
        assert_eq!(open_item(&opener(&v.log, Holder::Recovery(&v.recovery)), &entry, &wraps).unwrap().plaintext.to_vec(), b"token");
    }
}

#[test]
fn more_wraps_than_an_item_can_have_are_refused_before_they_are_read() {
    let mut v = vault();
    let wraps = wraps_for(&v, &Scope::AllDevices, 0);
    let padded: Vec<WrapRecord> = wraps.iter().cycle().take(MAX_DEVICES + 2).cloned().collect();
    // The entry commits to the unpadded set, so a check that hashed the records first would report
    // WrapSetMismatch.
    let (entry, _) = mismatched(&mut v, &Scope::AllDevices, wraps);
    assert_eq!(check_wraps(&v.log, &entry, &padded).unwrap_err(), ItemError::TooManyWraps(MAX_DEVICES + 2));
}

#[test]
fn scopes_and_bodies_are_bounded() {
    let key = ItemKey::generate(&mut TestRng::new(1));
    let mut rng = TestRng::new(2);
    assert_eq!(seal_wrapped(&mut rng, &context(1), SECRET, 0, &Scope::Devices(BTreeSet::new()), &key, b"x").unwrap_err(), ItemError::EmptyScope);
    let seventeen: BTreeSet<DeviceId> = (0..=u8::try_from(MAX_DEVICES).unwrap()).map(|n| DeviceId([n; 16])).collect();
    assert_eq!(seal_wrapped(&mut rng, &context(1), SECRET, 0, &Scope::Devices(seventeen), &key, b"x").unwrap_err(), ItemError::ScopeTooLarge);
    // A secret's class takes 6 bytes: the class, its access rule and the grace period.
    let overhead = 2 + 6 + 1 + 4 + 2 + 1 + 24 + 16;
    let largest = seal_wrapped(&mut rng, &context(1), SECRET, 0, &Scope::AllDevices, &key, &vec![0; MAX_BODY - overhead]).unwrap();
    assert_eq!(largest.len(), MAX_BODY);
    assert!(read_item_header(&largest).is_ok());
    // The header reader refuses a body longer than any sealer writes before reading it.
    let mut longer = largest;
    longer.push(0);
    assert_eq!(read_item_header(&longer), Err(DecodeError::BodyTooLarge(u32::try_from(MAX_BODY + 1).unwrap())));
    assert_eq!(
        seal_wrapped(&mut rng, &context(1), SECRET, 0, &Scope::AllDevices, &key, &vec![0; MAX_BODY - overhead + 1]).unwrap_err(),
        ItemError::BodyTooLarge(MAX_BODY + 1)
    );
    let vault_key = VaultKey::from_bytes(&[1; 32]);
    let room = MAX_BODY - (overhead - 5) - (24 + 32 + 16);
    assert!(seal_under_vault_key(&mut rng, &vault_key, &context(1), Class::Settings, 0, &key, &vec![0; room]).is_ok());
    assert!(seal_under_vault_key(&mut rng, &vault_key, &context(1), Class::Settings, 0, &key, &vec![0; room + 1]).is_err());
}

#[test]
fn malformed_item_headers_and_wrap_records_are_refused() {
    let key = ItemKey::generate(&mut TestRng::new(1));
    let mut rng = TestRng::new(2);
    let v = vault();
    let body = seal_wrapped(&mut rng, &context(1), SECRET, 7, &devices(&[&v.b, &v.a]), &key, b"x").unwrap();
    let header = read_item_header(&body).unwrap();
    assert_eq!((header.generation, header.protection), (7, Protection::Wrapped));
    let set = |at: usize, value: u8| {
        let mut b = body.clone();
        b[at] = value;
        read_item_header(&b)
    };
    assert_eq!(set(1, 2), Err(DecodeError::UnsupportedVersion(2)));
    assert_eq!(set(2, 3), Err(DecodeError::Malformed("item class")));
    // An unknown access rule, and a grace period on a rule that has none.
    assert_eq!(set(3, 4), Err(DecodeError::Malformed("secret access")));
    assert_eq!(set(7, 1), Err(DecodeError::Malformed("secret access")));
    assert_eq!(set(8, 3), Err(DecodeError::Malformed("key protection")));
    // Under the vault key with a device-list scope.
    assert_eq!(set(8, 1), Err(DecodeError::Malformed("key protection")));
    assert_eq!(set(13, 9), Err(DecodeError::Malformed("scope")));
    // The two ids out of order: the first id's bytes set past the second's.
    assert_eq!(set(15, 0xFF), Err(DecodeError::Malformed("scope")));
    assert_eq!(read_item_header(&body[..body.len() - 1 - 24 - 16]), Err(DecodeError::Truncated));

    let record = wraps_for(&v, &Scope::AllDevices, 0).into_iter().find(|w| w.recipient() == Recipient::Recovery).unwrap();
    let bytes = record.to_bytes();
    assert_eq!(WrapRecord::from_bytes(&bytes).unwrap(), record);
    let mut named = bytes.clone();
    named[2 + 16 + 16 + 4 + 1] = 1;
    assert_eq!(WrapRecord::from_bytes(&named), Err(DecodeError::Malformed("wrap recipient")));
    let mut kind = bytes.clone();
    kind[2 + 16 + 16 + 4] = 3;
    assert_eq!(WrapRecord::from_bytes(&kind), Err(DecodeError::Malformed("wrap recipient")));
    let mut long = bytes.clone();
    long.push(0);
    assert_eq!(WrapRecord::from_bytes(&long), Err(DecodeError::TrailingBytes));
    assert_eq!(WrapRecord::from_bytes(&bytes[..bytes.len() - 1]), Err(DecodeError::Truncated));
}

#[test]
fn keys_and_opened_items_show_nothing_secret_in_debug() {
    assert_eq!(format!("{:?}", VaultKey::from_bytes(&[0x41; 32])), "VaultKey(..)");
    assert_eq!(format!("{:?}", ItemKey::generate(&mut TestRng::new(1))), "ItemKey(..)");
    let mut v = vault();
    let key = ItemKey::generate(&mut TestRng::new(1));
    let scope = Scope::ThisDevice(v.a.id);
    let (entry, wraps) = write_scoped(&mut v, &scope, 0, &key, b"hunter2");
    let opened = open_item(&opener(&v.log, Holder::Device(v.a.id, &v.a.wrap)), &entry, &wraps).unwrap();
    let shown = format!("{opened:?}");
    assert!(!shown.contains("hunter2") && !shown.contains("104, 117"), "{shown}");
}
