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
        let context = ItemContext { vault: self.log.vault(), item, writer: self.a.id, counter, basis: Basis::default() };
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
    assert_eq!(gate.admit(&v.log, &entry, 10).unwrap_err(), ItemError::PresenceNeeded);

    let grant = gate.confirm(&v.log, &entry, 10).unwrap();
    assert_eq!(&open_secret(&v.opener(), &entry, &wraps, grant).unwrap().plaintext[..], b"deploy key");
    // Presence on every use: the confirmation leaves no grace period behind.
    assert_eq!(gate.admit(&v.log, &entry, 10).unwrap_err(), ItemError::PresenceNeeded);

    // A grant opens only the entry it was given for: not another item, nor another version.
    let for_other = gate.confirm(&v.log, &other, 11).unwrap();
    assert_eq!(open_secret(&v.opener(), &entry, &wraps, for_other).unwrap_err(), ItemError::GrantNotForEntry);
    let (second, second_wraps) = v.write(ITEM, 2, Class::Secret(Access::Presence), b"rotated key");
    let for_first = gate.confirm(&v.log, &entry, 12).unwrap();
    assert_eq!(open_secret(&v.opener(), &second, &second_wraps, for_first).unwrap_err(), ItemError::GrantNotForEntry);
    assert_eq!(&open_secret(&v.opener(), &other, &other_wraps, gate.confirm(&v.log, &other, 13).unwrap()).unwrap().plaintext[..], b"other key");
}

#[test]
fn a_grace_period_lets_uses_through_until_it_ends() {
    let mut v = vault();
    let (entry, wraps) = v.write(ITEM, 1, Class::Secret(Access::Grace(1_000)), b"api token");
    let mut gate = PresenceGate::new();

    assert_eq!(gate.admit(&v.log, &entry, 0).unwrap_err(), ItemError::PresenceNeeded);
    gate.confirm(&v.log, &entry, 100).unwrap();
    for now in [100, 600, 1_099] {
        let grant = gate.admit(&v.log, &entry, now).unwrap();
        assert_eq!(&open_secret(&v.opener(), &entry, &wraps, grant).unwrap().plaintext[..], b"api token", "at {now}");
    }
    // Using the item does not extend the period.
    assert_eq!(gate.admit(&v.log, &entry, 1_100).unwrap_err(), ItemError::PresenceNeeded);
    // The item's record stays, without a period.
    assert_eq!(gate.len(), 1);
    assert!(!gate.end(VAULT, ITEM));

    // A clock moved back before the confirmation ends the period, so moving it forward again
    // does not reopen it.
    gate.confirm(&v.log, &entry, 5_000).unwrap();
    assert_eq!(gate.admit(&v.log, &entry, 4_999).unwrap_err(), ItemError::PresenceNeeded);
    assert_eq!(gate.admit(&v.log, &entry, 5_001).unwrap_err(), ItemError::PresenceNeeded);

    // The period belongs to the item, and ending it asks for presence again.
    gate.confirm(&v.log, &entry, 6_000).unwrap();
    assert!(gate.end(VAULT, ITEM));
    assert_eq!(gate.admit(&v.log, &entry, 6_001).unwrap_err(), ItemError::PresenceNeeded);
    gate.confirm(&v.log, &entry, 7_000).unwrap();
    gate.end_all();
    assert_eq!(gate.admit(&v.log, &entry, 7_001).unwrap_err(), ItemError::PresenceNeeded);
}

#[test]
fn a_confirmation_for_one_vaults_item_does_not_open_another_vaults_item_with_its_id() {
    let mut ours = vault();
    let (mine, wraps) = ours.write(ITEM, 1, Class::Secret(Access::Grace(60_000)), b"ours");
    let theirs_id = VaultId([0x5A; 16]);
    let mut theirs = vault_with_id(theirs_id);
    let (other, _) = theirs.write(ITEM, 1, Class::Secret(Access::Grace(60_000)), b"theirs");

    let mut gate = PresenceGate::new();
    gate.confirm(&theirs.log, &other, 0).unwrap();
    assert!(gate.admit(&theirs.log, &other, 1).is_ok());
    assert_eq!(gate.admit(&ours.log, &mine, 1).unwrap_err(), ItemError::PresenceNeeded);
    // Ending the other vault's period leaves this vault's period in place.
    gate.confirm(&ours.log, &mine, 2).unwrap();
    assert!(gate.end(theirs_id, ITEM));
    let grant = gate.admit(&ours.log, &mine, 3).unwrap();
    assert_eq!(&open_secret(&ours.opener(), &mine, &wraps, grant).unwrap().plaintext[..], b"ours");
}

#[test]
fn a_later_version_shortens_or_ends_a_grace_period_and_never_extends_it() {
    let mut v = vault();
    let (first, _) = v.write(ITEM, 1, Class::Secret(Access::Grace(1_000)), b"v1");
    let (shorter, _) = v.write(ITEM, 2, Class::Secret(Access::Grace(500)), b"v2");
    let (longer, _) = v.write(ITEM, 3, Class::Secret(Access::Grace(MAX_GRACE_MS)), b"v3");
    let (every_use, _) = v.write(ITEM, 4, Class::Secret(Access::Presence), b"v4");

    // A version with a shorter period shortens the item's period for the versions after it.
    let mut gate = PresenceGate::new();
    gate.confirm(&v.log, &first, 0).unwrap();
    assert!(gate.admit(&v.log, &shorter, 400).is_ok());
    assert!(gate.admit(&v.log, &longer, 499).is_ok());
    assert_eq!(gate.admit(&v.log, &longer, 500).unwrap_err(), ItemError::PresenceNeeded);

    // A version with a longer period does not extend it.
    let mut gate = PresenceGate::new();
    gate.confirm(&v.log, &first, 0).unwrap();
    assert!(gate.admit(&v.log, &longer, 999).is_ok());
    assert_eq!(gate.admit(&v.log, &longer, 1_000).unwrap_err(), ItemError::PresenceNeeded);

    // A version opened after its own shorter period has passed ends the item's period.
    let mut gate = PresenceGate::new();
    gate.confirm(&v.log, &first, 0).unwrap();
    assert_eq!(gate.admit(&v.log, &shorter, 600).unwrap_err(), ItemError::PresenceNeeded);
    assert_eq!(gate.admit(&v.log, &longer, 700).unwrap_err(), ItemError::PresenceNeeded);

    // Confirming presence for a version that needs it on every use ends the item's period.
    let mut gate = PresenceGate::new();
    gate.confirm(&v.log, &longer, 2_000).unwrap();
    gate.confirm(&v.log, &every_use, 2_002).unwrap();
    assert_eq!(gate.admit(&v.log, &longer, 2_003).unwrap_err(), ItemError::PresenceNeeded);
}

#[test]
fn a_version_that_needs_presence_on_every_use_ends_the_period_of_every_version() {
    let mut v = vault();
    let (first, _) = v.write(ITEM, 1, Class::Secret(Access::Grace(60_000)), b"v1");
    let (every_use, _) = v.write(ITEM, 2, Class::Secret(Access::Presence), b"v2");
    let (loosened, _) = v.write(ITEM, 3, Class::Secret(Access::Grace(60_000)), b"v3");
    let mut gate = PresenceGate::new();

    gate.confirm(&v.log, &first, 0).unwrap();
    assert_eq!(gate.admit(&v.log, &every_use, 10).unwrap_err(), ItemError::PresenceNeeded);
    // Neither a later version that loosens the rule again nor the earlier one opens without the
    // user's presence.
    assert_eq!(gate.admit(&v.log, &loosened, 20).unwrap_err(), ItemError::PresenceNeeded);
    assert_eq!(gate.admit(&v.log, &first, 20).unwrap_err(), ItemError::PresenceNeeded);
}

#[test]
fn a_superseded_version_opens_only_with_the_users_presence() {
    let mut v = vault();
    let (first, wraps) = v.write(ITEM, 1, Class::Secret(Access::Grace(60_000)), b"v1");
    let (second, _) = v.write(ITEM, 2, Class::Secret(Access::Grace(60_000)), b"v2");
    let (third, _) = v.write(ITEM, 3, Class::Secret(Access::Presence), b"v3");
    let mut gate = PresenceGate::new();

    gate.confirm(&v.log, &first, 0).unwrap();
    assert!(gate.admit(&v.log, &second, 1).is_ok());
    assert_eq!(gate.admit(&v.log, &first, 2).unwrap_err(), ItemError::PresenceNeeded);
    // Refusing the superseded version leaves the period of the newer one in place.
    assert!(gate.admit(&v.log, &second, 3).is_ok());

    // Confirming presence for a superseded version opens it once and starts no period, even
    // after the period of the newer version has ended.
    let grant = gate.confirm(&v.log, &first, 4).unwrap();
    assert_eq!(&open_secret(&v.opener(), &first, &wraps, grant).unwrap().plaintext[..], b"v1");
    gate.confirm(&v.log, &third, 5).unwrap();
    gate.confirm(&v.log, &first, 6).unwrap();
    assert_eq!(gate.admit(&v.log, &first, 7).unwrap_err(), ItemError::PresenceNeeded);
}

#[test]
fn a_version_that_loses_an_equal_counter_tie_opens_only_with_the_users_presence() {
    let mut v = vault();
    let b = Device::new(2);
    let add = sign_next(&v.log, &v.a, &b.add(0));
    v.log.accept(&add).unwrap();
    // The lower device id wins the tie, even when the other device writes later in the log.
    let (winner, _) = v.write(ITEM, 1, Class::Secret(Access::Presence), b"winner");
    let scope = Scope::ThisDevice(b.id);
    let key = ItemKey::generate(&mut v.rng);
    let context = ItemContext { vault: VAULT, item: ITEM, writer: b.id, counter: 1, basis: Basis::default() };
    let body = seal_wrapped(&mut v.rng, &context, Class::Secret(Access::Grace(60_000)), 0, &scope, &key, b"loser").unwrap();
    let writer = Writer { log: &v.log, device: b.id, signing_key: &b.key, epoch: 0 };
    let wraps = wrap_to_scope(&mut v.rng, &writer, ITEM, 0, &scope, &key).unwrap();
    let loser = sign_next(&v.log, &b, &EntryDraft::item(ITEM, 1, wrap_set_hash(&wraps), body, 0).unwrap());
    v.log.accept(&loser).unwrap();
    let mut gate = PresenceGate::new();

    assert_eq!(gate.admit(&v.log, &winner, 100).unwrap_err(), ItemError::PresenceNeeded);
    gate.confirm(&v.log, &loser, 101).unwrap();
    assert_eq!(gate.admit(&v.log, &loser, 102).unwrap_err(), ItemError::PresenceNeeded);
}

#[test]
fn admission_before_confirmation_remembers_the_newer_version() {
    let mut v = vault();
    let (first, _) = v.write(ITEM, 1, Class::Secret(Access::Grace(1_000)), b"v1");
    let (second, _) = v.write(ITEM, 2, Class::Secret(Access::Presence), b"v2");
    let mut gate = PresenceGate::new();

    assert_eq!(gate.admit(&v.log, &second, 100).unwrap_err(), ItemError::PresenceNeeded);
    gate.confirm(&v.log, &first, 100).unwrap();
    assert_eq!(gate.admit(&v.log, &first, 101).unwrap_err(), ItemError::PresenceNeeded);
}

#[test]
fn an_older_version_ends_the_period_when_the_clock_moves_back_or_the_period_ends() {
    let mut v = vault();
    let (first, _) = v.write(ITEM, 1, Class::Secret(Access::Grace(1_000)), b"v1");
    let (second, _) = v.write(ITEM, 2, Class::Secret(Access::Grace(1_000)), b"v2");

    for now in [99, 1_100, 1_101] {
        let mut gate = PresenceGate::new();
        gate.confirm(&v.log, &second, 100).unwrap();
        assert_eq!(gate.admit(&v.log, &first, now).unwrap_err(), ItemError::PresenceNeeded);
        assert_eq!(gate.admit(&v.log, &second, 101).unwrap_err(), ItemError::PresenceNeeded);
    }
}

#[test]
fn settings_and_unattended_secrets_open_without_presence() {
    let mut v = vault();
    let (login, wraps) = v.write(ITEM, 1, Class::Secret(Access::Unattended), b"refresh token");
    assert_eq!(&open_item(&v.opener(), &login, &wraps).unwrap().plaintext[..], b"refresh token");

    let vault_key = VaultKey::from_bytes(&[0x33; 32]);
    let key = ItemKey::generate(&mut TestRng::new(1));
    let context = ItemContext { vault: VAULT, item: OTHER, writer: v.a.id, counter: 1, basis: Basis::default() };
    let body = seal_under_vault_key(&mut TestRng::new(2), &vault_key, &context, Class::Settings, 0, &key, b"theme = dark").unwrap();
    let settings = v.append(OTHER, 1, &[], body);
    let opener = Opener { vault_key: Some(&vault_key), ..v.opener() };
    let mut gate = PresenceGate::new();
    for (entry, wraps) in [(&login, &wraps[..]), (&settings, &[][..])] {
        let grant = gate.admit(&v.log, entry, 0).unwrap();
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
    let context = ItemContext { vault: VAULT, item: ITEM, writer: v.a.id, counter: 1, basis: Basis::default() };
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
    let context = ItemContext { vault: VAULT, item: ITEM, writer: Device::new(1).id, counter: 1, basis: Basis::default() };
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
    gate.confirm(&v.log, &late, 0).unwrap();
    gate.confirm(&v.log, &soon, 0).unwrap();
    gate.confirm(&v.log, &third, 10).unwrap();
    assert_eq!(gate.len(), 2);
    assert_eq!(gate.admit(&v.log, &soon, 20).unwrap_err(), ItemError::PresenceNeeded);
    assert!(gate.admit(&v.log, &late, 20).is_ok());
    assert!(gate.admit(&v.log, &third, 20).is_ok());
    // Confirming an item that has a period replaces it and drops nothing.
    gate.confirm(&v.log, &late, 30).unwrap();
    assert!(gate.admit(&v.log, &third, 40).is_ok());

    let mut none = PresenceGate::with_capacity(0);
    none.confirm(&v.log, &soon, 0).unwrap();
    assert_eq!(none.admit(&v.log, &soon, 1).unwrap_err(), ItemError::PresenceNeeded);
}

#[test]
fn admission_to_a_full_gate_keeps_every_running_period() {
    let mut v = vault();
    let (soon, _) = v.write(ItemId([1; 16]), 1, Class::Secret(Access::Grace(1_000)), b"x");
    let (late, _) = v.write(ItemId([2; 16]), 1, Class::Secret(Access::Grace(5_000)), b"x");
    let (first, _) = v.write(ITEM, 1, Class::Secret(Access::Grace(1_000)), b"v1");
    let (second, _) = v.write(ITEM, 2, Class::Secret(Access::Presence), b"v2");
    let mut gate = PresenceGate::with_capacity(2);
    gate.confirm(&v.log, &soon, 0).unwrap();
    gate.confirm(&v.log, &late, 0).unwrap();

    assert_eq!(gate.admit(&v.log, &second, 10).unwrap_err(), ItemError::PresenceNeeded);
    assert_eq!(gate.len(), 2);
    assert!(gate.admit(&v.log, &soon, 20).is_ok());
    assert!(gate.admit(&v.log, &late, 20).is_ok());

    // Admission replaces a record without a period and remembers the new item's version.
    assert_eq!(gate.admit(&v.log, &soon, 1_000).unwrap_err(), ItemError::PresenceNeeded);
    assert_eq!(gate.admit(&v.log, &second, 1_001).unwrap_err(), ItemError::PresenceNeeded);
    gate.confirm(&v.log, &first, 1_002).unwrap();
    assert_eq!(gate.admit(&v.log, &first, 1_003).unwrap_err(), ItemError::PresenceNeeded);
    assert!(gate.admit(&v.log, &late, 1_003).is_ok());
    assert_eq!(gate.len(), 2);

    let mut none = PresenceGate::with_capacity(0);
    assert_eq!(none.admit(&v.log, &second, 0).unwrap_err(), ItemError::PresenceNeeded);
    assert!(none.is_empty());
}

#[test]
fn admission_to_a_full_gate_drops_a_period_that_has_ended() {
    let mut v = vault();
    let (soon, _) = v.write(ItemId([1; 16]), 1, Class::Secret(Access::Grace(1_000)), b"x");
    let (late, _) = v.write(ItemId([2; 16]), 1, Class::Secret(Access::Grace(1_000)), b"x");
    let (first, _) = v.write(ITEM, 1, Class::Secret(Access::Grace(1_000)), b"v1");
    let (second, _) = v.write(ITEM, 2, Class::Secret(Access::Presence), b"v2");
    let mut gate = PresenceGate::with_capacity(2);
    gate.confirm(&v.log, &soon, 0).unwrap();
    gate.confirm(&v.log, &late, 0).unwrap();

    // Both periods have ended, though neither item was given to the gate since.
    assert_eq!(gate.admit(&v.log, &second, 5_000).unwrap_err(), ItemError::PresenceNeeded);
    assert_eq!(gate.len(), 2);
    gate.confirm(&v.log, &first, 5_001).unwrap();
    assert_eq!(gate.admit(&v.log, &first, 5_002).unwrap_err(), ItemError::PresenceNeeded);
}

#[test]
fn confirmation_in_a_full_gate_drops_a_period_that_has_ended_before_a_record_without_one() {
    let mut v = vault();
    let (ended, _) = v.write(ItemId([1; 16]), 1, Class::Secret(Access::Grace(1_000)), b"x");
    let (new, _) = v.write(ItemId([2; 16]), 1, Class::Secret(Access::Grace(1_000)), b"x");
    let (first, _) = v.write(ITEM, 1, Class::Secret(Access::Grace(1_000)), b"v1");
    let (second, _) = v.write(ITEM, 2, Class::Secret(Access::Presence), b"v2");
    let mut gate = PresenceGate::with_capacity(2);
    gate.confirm(&v.log, &ended, 0).unwrap();
    assert_eq!(gate.admit(&v.log, &second, 10).unwrap_err(), ItemError::PresenceNeeded);

    // The record of the newer version stays; the period that ended at 1,000 goes.
    gate.confirm(&v.log, &new, 5_000).unwrap();
    assert_eq!(gate.len(), 2);
    gate.confirm(&v.log, &first, 5_001).unwrap();
    assert_eq!(gate.admit(&v.log, &first, 5_002).unwrap_err(), ItemError::PresenceNeeded);
    assert!(gate.admit(&v.log, &new, 5_002).is_ok());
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
    assert_eq!(gate.admit(&v.log, &add, 0).unwrap_err(), ItemError::NotAnItem);
    assert_eq!(gate.confirm(&v.log, &add, 0).unwrap_err(), ItemError::NotAnItem);
    let junk = v.append(ITEM, 1, &[], vec![0; 8]);
    assert!(matches!(gate.confirm(&v.log, &junk, 0), Err(ItemError::Decode(_))));
    assert!(gate.is_empty());
}

#[test]
fn an_entry_the_log_does_not_hold_leaves_an_items_period_as_it_was() {
    let mut v = vault();
    let grace = Class::Secret(Access::Grace(1_000));
    let mut fork = vault();
    let (unheld, _) = fork.write(ITEM, 9, grace, b"not in the log");
    let (held, wraps) = v.write(ITEM, 1, grace, b"api token");
    let mut gate = PresenceGate::new();

    gate.confirm(&v.log, &held, 0).unwrap();
    assert_eq!(gate.admit(&v.log, &unheld, 1).unwrap_err(), ItemError::NotInLog);
    assert_eq!(gate.confirm(&v.log, &unheld, 2).unwrap_err(), ItemError::NotInLog);
    let grant = gate.admit(&v.log, &held, 3).unwrap();
    assert_eq!(&open_secret(&v.opener(), &held, &wraps, grant).unwrap().plaintext[..], b"api token");
}
