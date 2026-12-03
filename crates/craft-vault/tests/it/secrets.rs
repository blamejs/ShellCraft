//! Secret items and the user's presence: the access rule in an item's header, grants from a
//! presence gate, grace periods by a clock the test controls, and the gate's bound.

use craft_vault::{
    Access, Basis, Class, DecodeError, Entry, EntryDraft, EntryHash, Holder, ItemContext, ItemError, ItemId, ItemKey, Log, MAX_GRACE_MS, Opener,
    PresenceGate, Scope, VaultId, VaultKey, WrapRecord, Writer, open_item, open_secret, read_item_header, seal_under_vault_key, seal_wrapped,
    wrap_set_hash, wrap_to_scope,
};

use crate::support::{Device, TestRng, VAULT, new_log, sign_next};

const ITEM: ItemId = ItemId([0x21; 16]);
const OTHER: ItemId = ItemId([0x22; 16]);

/// A vault with one device, `a`, which writes every version.
struct Vault {
    a: Device,
    log: Log,
    rng: TestRng,
}

fn vault() -> Vault {
    let a = Device::new(1);
    let (log, _) = new_log(&a);
    Vault { a, log, rng: TestRng::new(9) }
}

/// A vault with the id `id` and the same device as [`vault`].
fn vault_with_id(id: VaultId) -> Vault {
    let a = Device::new(1);
    let mut log = Log::new(id, a.id, a.key.verifying_key());
    let genesis = sign_next(&log, &a, &a.add(0));
    log.accept(&genesis).unwrap();
    Vault { a, log, rng: TestRng::new(9) }
}

impl Vault {
    /// Seals `text` as version `counter` of `item` with `class`, wrapped to this device only, and
    /// appends it.
    fn write(&mut self, item: ItemId, counter: u64, class: Class, text: &[u8]) -> (Entry, Vec<WrapRecord>) {
        let scope = Scope::ThisDevice(self.a.id);
        let key = ItemKey::generate(&mut self.rng);
        let context = ItemContext { vault: self.log.vault(), item, counter, basis: Basis::default() };
        let body = seal_wrapped(&mut self.rng, &context, class, 0, &scope, &key, text).unwrap();
        let writer = Writer { log: &self.log, device: self.a.id, signing_key: &self.a.key, epoch: 0 };
        let wraps = wrap_to_scope(&mut self.rng, &writer, item, 0, &scope, &key).unwrap();
        let entry = self.append(item, counter, &wraps, body);
        (entry, wraps)
    }

    /// Appends version `counter` of `item` with `body` and the hash of `wraps`, or the zero hash
    /// when there are none, as for a key under the vault key.
    fn append(&mut self, item: ItemId, counter: u64, wraps: &[WrapRecord], body: Vec<u8>) -> Entry {
        let hash = if wraps.is_empty() { EntryHash::ZERO } else { wrap_set_hash(wraps) };
        let entry = sign_next(&self.log, &self.a, &EntryDraft::item(item, counter, hash, body, 0).unwrap());
        self.log.accept(&entry).unwrap();
        entry
    }

    fn opener(&self) -> Opener<'_> {
        Opener { log: &self.log, holder: Holder::Device(self.a.id, &self.a.wrap), vault_key: None, min_epoch: 0 }
    }
}

#[test]
fn a_secret_that_needs_presence_opens_only_with_a_grant_for_its_entry() {
    let mut v = vault();
    let (entry, wraps) = v.write(ITEM, 1, Class::Secret(Access::Presence), b"deploy key");
    let (other, other_wraps) = v.write(OTHER, 1, Class::Secret(Access::Presence), b"other key");
    let mut gate = PresenceGate::new();

    assert_eq!(open_item(&v.opener(), &entry, &wraps).unwrap_err(), ItemError::PresenceNeeded);
    assert_eq!(gate.admit(&entry, 10).unwrap_err(), ItemError::PresenceNeeded);

    let grant = gate.confirm(&entry, 10).unwrap();
    assert_eq!(&open_secret(&v.opener(), &entry, &wraps, grant).unwrap().plaintext[..], b"deploy key");
    // Presence on every use: the confirmation leaves no grace period behind.
    assert_eq!(gate.admit(&entry, 10).unwrap_err(), ItemError::PresenceNeeded);

    // A grant opens only the entry it was given for: not another item, nor another version.
    let for_other = gate.confirm(&other, 11).unwrap();
    assert_eq!(open_secret(&v.opener(), &entry, &wraps, for_other).unwrap_err(), ItemError::GrantNotForEntry);
    let (second, second_wraps) = v.write(ITEM, 2, Class::Secret(Access::Presence), b"rotated key");
    let for_first = gate.confirm(&entry, 12).unwrap();
    assert_eq!(open_secret(&v.opener(), &second, &second_wraps, for_first).unwrap_err(), ItemError::GrantNotForEntry);
    assert_eq!(&open_secret(&v.opener(), &other, &other_wraps, gate.confirm(&other, 13).unwrap()).unwrap().plaintext[..], b"other key");
}

#[test]
fn a_grace_period_lets_uses_through_until_it_ends() {
    let mut v = vault();
    let (entry, wraps) = v.write(ITEM, 1, Class::Secret(Access::Grace(1_000)), b"api token");
    let mut gate = PresenceGate::new();

    assert_eq!(gate.admit(&entry, 0).unwrap_err(), ItemError::PresenceNeeded);
    gate.confirm(&entry, 100).unwrap();
    for now in [100, 600, 1_099] {
        let grant = gate.admit(&entry, now).unwrap();
        assert_eq!(&open_secret(&v.opener(), &entry, &wraps, grant).unwrap().plaintext[..], b"api token", "at {now}");
    }
    // Using the item does not extend the period.
    assert_eq!(gate.admit(&entry, 1_100).unwrap_err(), ItemError::PresenceNeeded);
    assert!(gate.is_empty());

    // A clock moved back before the confirmation ends the period, so moving it forward again
    // does not reopen it.
    gate.confirm(&entry, 5_000).unwrap();
    assert_eq!(gate.admit(&entry, 4_999).unwrap_err(), ItemError::PresenceNeeded);
    assert_eq!(gate.admit(&entry, 5_001).unwrap_err(), ItemError::PresenceNeeded);

    // The period belongs to the item, and ending it asks for presence again.
    gate.confirm(&entry, 6_000).unwrap();
    assert!(gate.end(VAULT, ITEM));
    assert_eq!(gate.admit(&entry, 6_001).unwrap_err(), ItemError::PresenceNeeded);
    gate.confirm(&entry, 7_000).unwrap();
    gate.end_all();
    assert_eq!(gate.admit(&entry, 7_001).unwrap_err(), ItemError::PresenceNeeded);
}

#[test]
fn a_confirmation_for_one_vaults_item_does_not_open_another_vaults_item_with_its_id() {
    let mut ours = vault();
    let (mine, wraps) = ours.write(ITEM, 1, Class::Secret(Access::Grace(60_000)), b"ours");
    let theirs_id = VaultId([0x5A; 16]);
    let mut theirs = vault_with_id(theirs_id);
    let (other, _) = theirs.write(ITEM, 1, Class::Secret(Access::Grace(60_000)), b"theirs");

    let mut gate = PresenceGate::new();
    gate.confirm(&other, 0).unwrap();
    assert!(gate.admit(&other, 1).is_ok());
    assert_eq!(gate.admit(&mine, 1).unwrap_err(), ItemError::PresenceNeeded);
    // Ending the other vault's period leaves this vault's period in place.
    gate.confirm(&mine, 2).unwrap();
    assert!(gate.end(theirs_id, ITEM));
    let grant = gate.admit(&mine, 3).unwrap();
    assert_eq!(&open_secret(&ours.opener(), &mine, &wraps, grant).unwrap().plaintext[..], b"ours");
}

#[test]
fn a_later_version_shortens_or_ends_a_grace_period_and_never_extends_it() {
    let mut v = vault();
    let (first, _) = v.write(ITEM, 1, Class::Secret(Access::Grace(1_000)), b"v1");
    let (shorter, _) = v.write(ITEM, 2, Class::Secret(Access::Grace(500)), b"v2");
    let (longer, _) = v.write(ITEM, 3, Class::Secret(Access::Grace(MAX_GRACE_MS)), b"v3");
    let (every_use, _) = v.write(ITEM, 4, Class::Secret(Access::Presence), b"v4");
    let mut gate = PresenceGate::new();

    gate.confirm(&first, 0).unwrap();
    assert!(gate.admit(&shorter, 400).is_ok());
    assert_eq!(gate.admit(&shorter, 600).unwrap_err(), ItemError::PresenceNeeded);
    assert!(gate.admit(&first, 600).is_ok());
    assert!(gate.admit(&longer, 999).is_ok());
    assert_eq!(gate.admit(&longer, 1_500).unwrap_err(), ItemError::PresenceNeeded);

    // Confirming presence for a version that needs it on every use ends the item's period.
    gate.confirm(&first, 2_000).unwrap();
    assert_eq!(gate.admit(&every_use, 2_001).unwrap_err(), ItemError::PresenceNeeded);
    gate.confirm(&every_use, 2_002).unwrap();
    assert_eq!(gate.admit(&first, 2_003).unwrap_err(), ItemError::PresenceNeeded);
}

#[test]
fn settings_and_unattended_secrets_open_without_presence() {
    let mut v = vault();
    let (login, wraps) = v.write(ITEM, 1, Class::Secret(Access::Unattended), b"refresh token");
    assert_eq!(&open_item(&v.opener(), &login, &wraps).unwrap().plaintext[..], b"refresh token");

    let vault_key = VaultKey::from_bytes(&[0x33; 32]);
    let key = ItemKey::generate(&mut TestRng::new(1));
    let context = ItemContext { vault: VAULT, item: OTHER, counter: 1, basis: Basis::default() };
    let body = seal_under_vault_key(&mut TestRng::new(2), &vault_key, &context, Class::Settings, 0, &key, b"theme = dark").unwrap();
    let settings = v.append(OTHER, 1, &[], body);
    let opener = Opener { vault_key: Some(&vault_key), ..v.opener() };
    let mut gate = PresenceGate::new();
    for (entry, wraps) in [(&login, &wraps[..]), (&settings, &[][..])] {
        let grant = gate.admit(entry, 0).unwrap();
        assert!(open_secret(&opener, entry, wraps, grant).is_ok());
    }
    assert!(gate.is_empty());
}

#[test]
fn a_secret_whose_access_rule_is_changed_does_not_open() {
    let mut v = vault();
    let vault_key = VaultKey::from_bytes(&[0x44; 32]);
    let key = ItemKey::generate(&mut TestRng::new(1));
    let scope = Scope::ThisDevice(v.a.id);
    let context = ItemContext { vault: VAULT, item: ITEM, counter: 1, basis: Basis::default() };
    let wrapped = seal_wrapped(&mut TestRng::new(2), &context, Class::Secret(Access::Presence), 0, &scope, &key, b"x").unwrap();
    let under_vault_key =
        seal_under_vault_key(&mut TestRng::new(3), &vault_key, &context, Class::Secret(Access::Grace(60_000)), 0, &key, b"x").unwrap();
    let writer = Writer { log: &v.log, device: v.a.id, signing_key: &v.a.key, epoch: 0 };
    let wraps = wrap_to_scope(&mut TestRng::new(4), &writer, ITEM, 0, &scope, &key).unwrap();
    for (mut body, wraps) in [(wrapped, wraps), (under_vault_key, Vec::new())] {
        // The rule byte set to open without presence, and the grace period cleared.
        body[3] = 3;
        body[4..8].fill(0);
        assert_eq!(read_item_header(&body).unwrap().class, Class::Secret(Access::Unattended));
        let relabeled = v.append(ITEM, 1, &wraps, body);
        let opener = Opener { vault_key: Some(&vault_key), ..v.opener() };
        assert_eq!(open_item(&opener, &relabeled, &wraps).unwrap_err(), ItemError::Open);
    }
}

#[test]
fn grace_periods_are_bounded_when_sealed_and_read() {
    let key = ItemKey::generate(&mut TestRng::new(1));
    let context = ItemContext { vault: VAULT, item: ITEM, counter: 1, basis: Basis::default() };
    let seal = |access| seal_wrapped(&mut TestRng::new(2), &context, Class::Secret(access), 0, &Scope::AllDevices, &key, b"x");
    assert_eq!(seal(Access::Grace(0)).unwrap_err(), ItemError::BadGrace(0));
    assert_eq!(seal(Access::Grace(MAX_GRACE_MS + 1)).unwrap_err(), ItemError::BadGrace(MAX_GRACE_MS + 1));
    let body = seal(Access::Grace(MAX_GRACE_MS)).unwrap();
    assert_eq!(read_item_header(&body).unwrap().class, Class::Secret(Access::Grace(MAX_GRACE_MS)));
    for ms in [0, MAX_GRACE_MS + 1] {
        let mut b = body.clone();
        b[4..8].copy_from_slice(&ms.to_be_bytes());
        assert_eq!(read_item_header(&b), Err(DecodeError::Malformed("secret access")), "{ms} ms");
    }
}

#[test]
fn a_full_gate_drops_the_period_that_ends_first() {
    let mut v = vault();
    let (soon, _) = v.write(ItemId([1; 16]), 1, Class::Secret(Access::Grace(1_000)), b"x");
    let (late, _) = v.write(ItemId([2; 16]), 1, Class::Secret(Access::Grace(5_000)), b"x");
    let (third, _) = v.write(ItemId([3; 16]), 1, Class::Secret(Access::Grace(2_000)), b"x");
    let mut gate = PresenceGate::with_capacity(2);
    gate.confirm(&late, 0).unwrap();
    gate.confirm(&soon, 0).unwrap();
    gate.confirm(&third, 10).unwrap();
    assert_eq!(gate.len(), 2);
    assert_eq!(gate.admit(&soon, 20).unwrap_err(), ItemError::PresenceNeeded);
    assert!(gate.admit(&late, 20).is_ok());
    assert!(gate.admit(&third, 20).is_ok());
    // Confirming an item that has a period replaces it and drops nothing.
    gate.confirm(&late, 30).unwrap();
    assert!(gate.admit(&third, 40).is_ok());

    let mut none = PresenceGate::with_capacity(0);
    none.confirm(&soon, 0).unwrap();
    assert_eq!(none.admit(&soon, 1).unwrap_err(), ItemError::PresenceNeeded);
}

#[test]
fn a_rule_that_needs_less_presence_loosens_a_class() {
    let presence = Class::Secret(Access::Presence);
    let short = Class::Secret(Access::Grace(1_000));
    let long = Class::Secret(Access::Grace(60_000));
    let unattended = Class::Secret(Access::Unattended);
    let order = [presence, short, long, unattended, Class::Settings];
    for (i, from) in order.iter().enumerate() {
        for (j, to) in order.iter().enumerate() {
            assert_eq!(from.loosened_by(*to), j > i, "{from:?} to {to:?}");
        }
    }
}

#[test]
fn a_gate_refuses_entries_that_are_not_sealed_items() {
    let mut v = vault();
    let add = sign_next(&v.log, &v.a, &Device::new(2).add(0));
    v.log.accept(&add).unwrap();
    let mut gate = PresenceGate::new();
    assert_eq!(gate.admit(&add, 0).unwrap_err(), ItemError::NotAnItem);
    assert_eq!(gate.confirm(&add, 0).unwrap_err(), ItemError::NotAnItem);
    let junk = v.append(ITEM, 1, &[], vec![0; 8]);
    assert!(matches!(gate.confirm(&junk, 0), Err(ItemError::Decode(_))));
    assert!(gate.is_empty());
}
