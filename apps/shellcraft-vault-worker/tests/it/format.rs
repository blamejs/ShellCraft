//! The `vault-database` format: the Worker's own table and version are the registry row's, and a
//! database of each version opens with this build and keeps what it holds.

use std::path::Path;

use craft_vault_relay::{AppendBatch, Commit, CounterStamp, DeviceRecord, ItemId, LogHead, RelayStore, VaultId};
use shellcraft_formats::{FORMATS, Format, Marker};
use shellcraft_vault_worker::db::{Database, Value};
use shellcraft_vault_worker::store::SqlStore;

use crate::support::{Device, Sqlite, after, block_on};

const VAULT: VaultId = VaultId::from_bytes([0x5e; 16]);

/// The format's row in the registry.
fn row() -> &'static Format {
    FORMATS.iter().find(|format| format.name == "vault-database").unwrap()
}

/// Checks that the table the registry row names holds `version` and nothing else.
#[track_caller]
fn assert_version(db: &Sqlite, version: u32) {
    let Marker::VersionTable(table) = row().marker else { panic!("{:?}", row().marker) };
    assert_eq!(db.query(&format!("SELECT version FROM {table}"), &[]), Ok(vec![vec![Value::Integer(i64::from(version))]]));
}

#[test]
fn a_new_database_records_the_registry_version_in_the_registry_table() {
    assert_version(&Sqlite::migrated(), row().current);
}

#[test]
fn a_database_of_each_version_opens_and_keeps_what_it_holds() {
    let (first, second) = (Device::new(1), Device::new(2));
    let item = ItemId::from_bytes([3; 16]);
    for version in 1..=row().current {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixtures/vault-database/v{version}/vault.sql"));
        let db = Sqlite::new();
        db.execute(&std::fs::read_to_string(path).unwrap());
        // Opening migrates an older database, so the fixture's own version is read first.
        assert_version(&db, version);
        let store = SqlStore::open(db).unwrap();
        // The tables are those a new database gets, so no released migration was changed.
        assert_eq!(store.database().schema(), Sqlite::migrated().schema(), "v{version}");

        let head = LogHead { len: 2, hash: [0x11; 32] };
        let state = block_on(store.state(VAULT)).unwrap().unwrap();
        let devices = vec![DeviceRecord { last_counter: 7, ..first.record() }, DeviceRecord { last_counter: u64::MAX, ..second.record() }];
        assert_eq!((state.head, state.devices), (head, devices), "v{version}");
        assert_eq!(block_on(store.entries(VAULT, 0, 10, usize::MAX)), Ok(vec![b"entry 0".to_vec(), b"entry 1".to_vec()]), "v{version}");
        assert_eq!(block_on(store.heads(VAULT)), Ok(vec![(first.id, b"head".to_vec())]), "v{version}");
        assert_eq!(block_on(store.wraps(VAULT, item)), Ok(Some(b"wraps".to_vec())), "v{version}");

        // The stored counter still refuses a replay, and the log goes on from the stored head.
        let entry = first.item(VAULT, head, b"next");
        let append = |counter| {
            let counter = CounterStamp { device: first.id, counter };
            let batch = AppendBatch { expected: head, entries: vec![&entry[..]], head: after(head, &entry), added: vec![], counter };
            block_on(store.append(VAULT, &batch))
        };
        assert_eq!(append(7), Ok(Commit::Replayed { last: 7 }), "v{version}");
        assert_eq!(append(8), Ok(Commit::Done), "v{version}");
    }
}
