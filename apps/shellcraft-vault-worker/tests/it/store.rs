//! The store on a vault's SQLite database: each call is one transaction that keeps all of its
//! changes or none, the log stays one chain, counters keep their full range, and a database with
//! no schema is not written to until a vault is created on it.

use craft_vault_relay::{AppendBatch, Commit, CounterStamp, LogHead, RelayStore, VaultId};
use shellcraft_vault_worker::db::MAX_INTEGER;
use shellcraft_vault_worker::schema;
use shellcraft_vault_worker::store::SqlStore;

use crate::support::{Device, EMPTY, Sqlite, after, block_on, store};

const VAULT: VaultId = VaultId::from_bytes([0x5e; 16]);

/// A store holding a vault whose first entry enrolls `device`, and the vault's head.
fn vault(device: &Device) -> (SqlStore<Sqlite>, LogHead) {
    let store = store();
    let genesis = device.enroll(VAULT, EMPTY, device);
    let head = after(EMPTY, &genesis);
    assert!(block_on(store.create(VAULT, &genesis, head, device.record())).unwrap());
    (store, head)
}

fn stamp(device: &Device, counter: u64) -> CounterStamp {
    CounterStamp { device: device.id, counter }
}

/// A batch of one entry after `head`, enrolling no device.
fn batch(head: LogHead, entry: &[u8], counter: CounterStamp) -> AppendBatch<'_> {
    AppendBatch { expected: head, entries: vec![entry], head: after(head, entry), added: vec![], counter }
}

#[test]
fn a_vault_is_created_once() {
    let device = Device::new(1);
    let (store, head) = vault(&device);
    let genesis = device.enroll(VAULT, EMPTY, &device);
    assert!(!block_on(store.create(VAULT, &genesis, head, device.record())).unwrap());
    let state = block_on(store.state(VAULT)).unwrap().unwrap();
    assert_eq!((state.head, state.devices), (head, vec![device.record()]));
}

#[test]
fn an_append_that_follows_a_moved_head_changes_nothing() {
    let device = Device::new(1);
    let (store, head) = vault(&device);
    let first = device.item(VAULT, head, b"one");
    let second = device.item(VAULT, head, b"two");
    assert_eq!(block_on(store.append(VAULT, &batch(head, &first, stamp(&device, 1)))), Ok(Commit::Done));
    assert_eq!(block_on(store.append(VAULT, &batch(head, &second, stamp(&device, 2)))), Ok(Commit::NotHead(after(head, &first))));
    assert_eq!(block_on(store.entries(VAULT, 0, 10, usize::MAX)).unwrap().len(), 2);
    assert_eq!(block_on(store.state(VAULT)).unwrap().unwrap().devices[0].last_counter, 1, "the refused append's counter is not stored");
}

#[test]
fn a_failed_append_keeps_none_of_its_changes() {
    let (device, added) = (Device::new(1), Device::new(2));
    let (store, head) = vault(&device);
    let entry = device.enroll(VAULT, head, &added);
    let enrollment = (added.id, added.key.verifying_key().to_bytes());
    let batch = AppendBatch { expected: head, entries: vec![&entry], head: after(head, &entry), added: vec![enrollment], counter: stamp(&device, 1) };
    store.database().fail_on("UPDATE vault");
    assert!(block_on(store.append(VAULT, &batch)).is_err());
    assert_eq!(store.database().count("entries"), 1, "the entry row is undone");
    assert_eq!(store.database().count("devices"), 1, "the enrollment is undone");
    let state = block_on(store.state(VAULT)).unwrap().unwrap();
    assert_eq!((state.head, state.devices[0].last_counter), (head, 0));
}

#[test]
fn an_append_whose_counter_is_not_above_the_stored_one_keeps_nothing() {
    let (device, stranger) = (Device::new(1), Device::new(9));
    let (store, head) = vault(&device);
    let first = device.item(VAULT, head, b"one");
    assert_eq!(block_on(store.append(VAULT, &batch(head, &first, stamp(&device, 5)))), Ok(Commit::Done));
    let head = after(head, &first);
    let second = device.item(VAULT, head, b"two");
    for counter in [5, 4] {
        assert_eq!(block_on(store.append(VAULT, &batch(head, &second, stamp(&device, counter)))), Ok(Commit::Replayed { last: 5 }));
    }
    assert_eq!(block_on(store.append(VAULT, &batch(head, &second, stamp(&stranger, 1)))), Ok(Commit::NoVault), "a device the vault has not enrolled");
    assert_eq!(store.database().count("entries"), 2, "the refused appends wrote no entry");
    let state = block_on(store.state(VAULT)).unwrap().unwrap();
    assert_eq!((state.head, state.devices[0].last_counter), (head, 5));
}

#[test]
fn an_append_whose_new_length_does_not_count_its_entries_is_an_error() {
    let device = Device::new(1);
    let (store, head) = vault(&device);
    let entry = device.item(VAULT, head, b"one");
    for len in [head.len, head.len + 2, u64::MAX] {
        let wrong = AppendBatch { head: LogHead { len, hash: after(head, &entry).hash }, ..batch(head, &entry, stamp(&device, 1)) };
        assert!(block_on(store.append(VAULT, &wrong)).is_err(), "a new length of {len}");
    }
    assert_eq!(store.database().count("entries"), 1);
    let state = block_on(store.state(VAULT)).unwrap().unwrap();
    assert_eq!((state.head, state.devices[0].last_counter), (head, 0));
}

#[test]
fn a_store_on_a_database_with_no_schema_holds_no_vault_and_writes_nothing() {
    let device = Device::new(1);
    let store = SqlStore::open(Sqlite::new()).unwrap();
    assert!(!store.has_schema());
    let item = craft_vault_relay::ItemId::from_bytes([3; 16]);
    assert_eq!(block_on(store.state(VAULT)), Ok(None));
    assert_eq!(block_on(store.entries(VAULT, 0, 10, usize::MAX)), Ok(Vec::new()));
    assert_eq!(block_on(store.stamp(VAULT, stamp(&device, 1))), Ok(Commit::NoVault));
    assert_eq!(block_on(store.put_head(VAULT, stamp(&device, 2), b"head")), Ok(Commit::NoVault));
    assert_eq!(block_on(store.put_wraps(VAULT, item, stamp(&device, 3), b"wraps")), Ok(Commit::NoVault));
    assert_eq!(block_on(store.heads(VAULT)), Ok(Vec::new()));
    assert_eq!(block_on(store.wraps(VAULT, item)), Ok(None));
    let entry = device.item(VAULT, EMPTY, b"one");
    assert_eq!(block_on(store.append(VAULT, &batch(EMPTY, &entry, stamp(&device, 4)))), Ok(Commit::NoVault));
    assert_eq!(store.database().tables(), Vec::<String>::new());
}

#[test]
fn creating_a_vault_on_a_database_with_no_schema_migrates_it_in_the_same_transaction() {
    let device = Device::new(1);
    let genesis = device.enroll(VAULT, EMPTY, &device);
    let head = after(EMPTY, &genesis);

    let failing = SqlStore::open(Sqlite::new()).unwrap();
    failing.database().fail_on("INSERT INTO devices");
    assert!(block_on(failing.create(VAULT, &genesis, head, device.record())).is_err());
    assert_eq!(failing.database().tables(), Vec::<String>::new(), "a failed create leaves no tables");
    assert!(!failing.has_schema());

    let store = SqlStore::open(Sqlite::new()).unwrap();
    assert!(block_on(store.create(VAULT, &genesis, head, device.record())).unwrap());
    assert!(store.has_schema());
    assert_eq!(block_on(store.state(VAULT)).unwrap().unwrap().head, head);
    assert_eq!(schema::status(store.database()), Ok(schema::Status::Current));
}

#[test]
fn a_store_opened_on_an_older_schema_migrates_it_and_one_on_a_newer_schema_is_refused() {
    let older = Sqlite::new();
    older.execute(
        "CREATE TABLE schema_version (id INTEGER PRIMARY KEY CHECK (id = 0), version INTEGER NOT NULL); INSERT INTO schema_version VALUES (0, 0);",
    );
    assert_eq!(schema::status(&older), Ok(schema::Status::Older));
    let store = SqlStore::open(older).unwrap();
    assert!(store.has_schema());
    assert_eq!(schema::status(store.database()), Ok(schema::Status::Current));

    let newer = Sqlite::new();
    newer.execute(
        "CREATE TABLE schema_version (id INTEGER PRIMARY KEY CHECK (id = 0), version INTEGER NOT NULL); INSERT INTO schema_version VALUES (0, 99);",
    );
    assert_eq!(SqlStore::open(newer).err(), Some(schema::SchemaError::Newer { found: 99 }));
}

#[test]
fn counters_keep_their_full_range_and_refuse_a_replay() {
    let device = Device::new(1);
    let (store, _) = vault(&device);
    assert_eq!(block_on(store.stamp(VAULT, stamp(&device, u64::MAX))), Ok(Commit::Done));
    assert_eq!(block_on(store.stamp(VAULT, stamp(&device, u64::MAX))), Ok(Commit::Replayed { last: u64::MAX }));
    assert_eq!(block_on(store.state(VAULT)).unwrap().unwrap().devices[0].last_counter, u64::MAX);
    assert_eq!(block_on(store.stamp(VAULT, stamp(&Device::new(9), 1))), Ok(Commit::NoVault), "a device the vault has not enrolled");
}

#[test]
fn a_store_for_another_vault_holds_nothing_of_this_one() {
    let device = Device::new(1);
    let (store, _) = vault(&device);
    let other = VaultId::from_bytes([0x77; 16]);
    assert_eq!(block_on(store.state(other)), Ok(None));
    assert_eq!(block_on(store.entries(other, 0, 10, usize::MAX)), Ok(Vec::new()));
    assert_eq!(block_on(store.stamp(other, stamp(&device, 1))), Ok(Commit::NoVault));
    assert_eq!(block_on(store.put_head(other, stamp(&device, 2), b"head")), Ok(Commit::NoVault));
    assert_eq!(block_on(store.heads(other)), Ok(Vec::new()));
}

#[test]
fn a_read_stops_at_its_entry_and_byte_bounds() {
    let device = Device::new(1);
    let (store, mut head) = vault(&device);
    for n in 0..5u8 {
        let entry = device.item(VAULT, head, &vec![n; 1_000]);
        assert_eq!(block_on(store.append(VAULT, &batch(head, &entry, stamp(&device, u64::from(n) + 1)))), Ok(Commit::Done));
        head = after(head, &entry);
    }
    let read = |from, entries, bytes| block_on(store.entries(VAULT, from, entries, bytes)).unwrap();
    assert_eq!(read(0, 3, usize::MAX).len(), 3);
    let page = read(1, 10, 2_500);
    assert!(page.iter().map(Vec::len).sum::<usize>() <= 2_500 && page.len() == 2, "{} entries", page.len());
    assert_eq!(read(2, 10, 1).len(), 1, "the first entry comes whatever its length");
    assert_eq!(read(6, 10, usize::MAX), Vec::<Vec<u8>>::new());
    assert_eq!(read(u64::try_from(MAX_INTEGER).unwrap() + 1, 10, usize::MAX), Vec::<Vec<u8>>::new());
    assert_eq!(read(u64::MAX, 10, usize::MAX), Vec::<Vec<u8>>::new());
    assert_eq!(read(0, 0, usize::MAX), Vec::<Vec<u8>>::new());
}

#[test]
fn heads_and_wraps_are_replaced_and_read_back() {
    let device = Device::new(1);
    let (store, _) = vault(&device);
    let item = craft_vault_relay::ItemId::from_bytes([3; 16]);
    assert_eq!(block_on(store.put_head(VAULT, stamp(&device, 1), b"old")), Ok(Commit::Done));
    assert_eq!(block_on(store.put_head(VAULT, stamp(&device, 2), b"new")), Ok(Commit::Done));
    assert_eq!(block_on(store.heads(VAULT)), Ok(vec![(device.id, b"new".to_vec())]));
    assert_eq!(block_on(store.wraps(VAULT, item)), Ok(None));
    assert_eq!(block_on(store.put_wraps(VAULT, item, stamp(&device, 3), b"wraps")), Ok(Commit::Done));
    assert_eq!(block_on(store.put_wraps(VAULT, item, stamp(&device, 3), b"replayed")), Ok(Commit::Replayed { last: 3 }));
    assert_eq!(block_on(store.wraps(VAULT, item)), Ok(Some(b"wraps".to_vec())));
}
