//! The relay's state machine on the SQLite store with the vault entry reader, as the Durable
//! Object runs it.

use craft_vault_relay::{AuthError, Endpoint, LogHead, Relay, RelayError, Reply, Route, VaultId, frame};
use shellcraft_vault_worker::entry::VaultEntries;
use shellcraft_vault_worker::store::SqlStore;

use crate::support::{Device, EMPTY, FixedClock, Sqlite, Yielding, after, block_on, race, verifier};

const VAULT: VaultId = VaultId::from_bytes([0x5e; 16]);

/// A vault created on `db` whose first entry enrolls `device`, and its head.
fn create(db: &Sqlite, device: &Device) -> LogHead {
    let relay = Relay::new(SqlStore::new(db), FixedClock, VaultEntries, verifier());
    let genesis = device.enroll(VAULT, EMPTY, device);
    block_on(relay.create(VAULT, &genesis)).unwrap()
}

#[test]
fn a_device_appends_and_reads_back_its_entries() {
    let db = Sqlite::migrated();
    let device = Device::new(1);
    let head = create(&db, &device);
    let relay = Relay::new(SqlStore::new(&db), FixedClock, VaultEntries, verifier());
    let entry = device.item(VAULT, head, b"sealed item");
    let body = frame::join([&entry[..]]);
    let append = Route::new(VAULT, Endpoint::Append);
    assert_eq!(block_on(relay.handle(&append, &device.sign(&append, &body), &body)), Ok(Reply::Appended(after(head, &entry))));
    let read = Route::new(VAULT, Endpoint::Read { after: 1 });
    assert_eq!(block_on(relay.handle(&read, &device.sign(&read, b""), b"")), Ok(Reply::Entries(vec![entry])));
}

#[test]
fn a_client_delete_syncs_through_the_worker_relay() {
    let db = Sqlite::migrated();
    let device = Device::new(1);
    let head = create(&db, &device);
    let relay = Relay::new(SqlStore::new(&db), FixedClock, VaultEntries, verifier());
    let item = device.item(VAULT, head, b"sealed item");
    let item_head = after(head, &item);
    let draft = craft_vault::EntryDraft::delete(craft_vault::ItemId([0x42; 16]), item_head.len, 1_001);
    let delete = device.client_entry(VAULT, item_head, &draft);
    let body = frame::join([item.as_slice(), delete.as_slice()]);

    let append = Route::new(VAULT, Endpoint::Append);
    assert_eq!(block_on(relay.handle(&append, &device.sign(&append, &body), &body)), Ok(Reply::Appended(after(item_head, &delete))));
    let read = Route::new(VAULT, Endpoint::Read { after: 1 });
    assert_eq!(block_on(relay.handle(&read, &device.sign(&read, b""), b"")), Ok(Reply::Entries(vec![item, delete])));
}

#[test]
fn two_appends_that_interleave_at_every_await_keep_one_chain() {
    let db = Sqlite::migrated();
    let (first, second) = (Device::new(1), Device::new(2));
    let mut head = create(&db, &first);
    let relay = Relay::new(SqlStore::new(&db), FixedClock, VaultEntries, verifier());
    let enroll = first.enroll(VAULT, head, &second);
    let body = frame::join([&enroll[..]]);
    let append = Route::new(VAULT, Endpoint::Append);
    block_on(relay.handle(&append, &first.sign(&append, &body), &body)).unwrap();
    head = after(head, &enroll);

    // Both devices read the same head, then both append after it.
    let racing = Relay::new(Yielding(SqlStore::new(&db)), FixedClock, VaultEntries, verifier());
    let (a, b) = (first.item(VAULT, head, b"from the first"), second.item(VAULT, head, b"from the second"));
    let (body_a, body_b) = (frame::join([&a[..]]), frame::join([&b[..]]));
    let (auth_a, auth_b) = (first.sign(&append, &body_a), second.sign(&append, &body_b));
    let (result_a, result_b) = race(racing.handle(&append, &auth_a, &body_a), racing.handle(&append, &auth_b, &body_b));
    assert_eq!(result_a, Ok(Reply::Appended(after(head, &a))));
    assert_eq!(result_b, Err(RelayError::NotHead(after(head, &a))));
    assert_eq!(db.count("entries"), 3, "the log holds one entry after the head");
}

#[test]
fn a_replayed_request_is_refused_after_the_object_restarts() {
    let db = Sqlite::migrated();
    let device = Device::new(1);
    create(&db, &device);
    let heads = Route::new(VAULT, Endpoint::Heads);
    let header = device.sign(&heads, b"");
    let relay = Relay::new(SqlStore::new(&db), FixedClock, VaultEntries, verifier());
    assert!(block_on(relay.handle(&heads, &header, b"")).is_ok());
    drop(relay);
    // A new object on the same storage, as after an eviction.
    let restarted = Relay::new(SqlStore::new(&db), FixedClock, VaultEntries, verifier());
    assert_eq!(block_on(restarted.handle(&heads, &header, b"")), Err(RelayError::Auth(AuthError::Replayed { counter: 1, last: 1 })));
}

#[test]
fn an_append_replayed_while_it_is_in_flight_is_refused_as_a_replay() {
    let db = Sqlite::migrated();
    let device = Device::new(1);
    let head = create(&db, &device);
    let entry = device.item(VAULT, head, b"sealed item");
    let body = frame::join([&entry[..]]);
    let append = Route::new(VAULT, Endpoint::Append);
    let header = device.sign(&append, &body);
    // Both copies read the vault before either is stored, so the original moves the head the
    // replay expects.
    let relay = Relay::new(Yielding(SqlStore::new(&db)), FixedClock, VaultEntries, verifier());
    let (original, replay) = race(relay.handle(&append, &header, &body), relay.handle(&append, &header, &body));
    assert_eq!(original, Ok(Reply::Appended(after(head, &entry))));
    assert_eq!(replay, Err(RelayError::Auth(AuthError::Replayed { counter: 1, last: 1 })));
    assert_eq!(db.count("entries"), 2, "the replay stores no entry");
}

#[test]
fn an_unsigned_request_gets_the_same_answer_whether_the_vault_exists_or_not() {
    let db = Sqlite::migrated();
    let (device, stranger) = (Device::new(1), Device::new(8));
    create(&db, &device);
    let relay = Relay::new(SqlStore::new(&db), FixedClock, VaultEntries, verifier());
    let heads = Route::new(VAULT, Endpoint::Heads);
    let elsewhere = Route::new(VaultId::from_bytes([0x11; 16]), Endpoint::Heads);
    let here = block_on(relay.handle(&heads, &stranger.sign(&heads, b""), b""));
    let missing = block_on(relay.handle(&elsewhere, &stranger.sign(&elsewhere, b""), b""));
    assert_eq!(here, Err(RelayError::UnknownDevice));
    assert_eq!(here, missing);
}

#[test]
fn a_request_to_a_vault_never_created_leaves_its_database_empty() {
    let (device, stranger) = (Device::new(1), Device::new(8));
    let existing = Sqlite::migrated();
    create(&existing, &device);
    let empty = Sqlite::new();
    let entry = device.item(VAULT, EMPTY, b"sealed item");
    let body = frame::join([&entry[..]]);
    for endpoint in [Endpoint::Heads, Endpoint::Append, Endpoint::Read { after: 0 }] {
        let route = Route::new(VAULT, endpoint);
        // Unsigned and unenrolled requests get the answer they get from a vault that exists.
        for header in [String::new(), "not a signature".to_owned(), stranger.sign(&route, &body)] {
            let fresh = Relay::new(SqlStore::open(&empty).unwrap(), FixedClock, VaultEntries, verifier());
            let there = Relay::new(SqlStore::new(&existing), FixedClock, VaultEntries, verifier());
            assert_eq!(block_on(fresh.handle(&route, &header, &body)), block_on(there.handle(&route, &header, &body)), "{header:?}");
        }
        let fresh = Relay::new(SqlStore::open(&empty).unwrap(), FixedClock, VaultEntries, verifier());
        assert!(block_on(fresh.handle(&route, &device.sign(&route, &body), &body)).is_err());
    }
    assert_eq!(empty.tables(), Vec::<String>::new());
}

#[test]
fn an_append_with_an_entry_the_clients_would_not_read_is_refused() {
    let db = Sqlite::migrated();
    let device = Device::new(1);
    let head = create(&db, &device);
    let relay = Relay::new(SqlStore::new(&db), FixedClock, VaultEntries, verifier());
    let mut entry = device.item(VAULT, head, b"sealed item");
    *entry.last_mut().unwrap() ^= 1;
    let body = frame::join([&entry[..]]);
    let append = Route::new(VAULT, Endpoint::Append);
    assert!(matches!(block_on(relay.handle(&append, &device.sign(&append, &body), &body)), Err(RelayError::BadEntry { index: 0, .. })));
    assert_eq!(db.count("entries"), 1);
}
