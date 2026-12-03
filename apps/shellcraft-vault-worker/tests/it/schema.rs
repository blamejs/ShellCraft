//! Migrations run once, all or nothing, and never on a database a newer service migrated; the
//! status is read without writing.

use shellcraft_vault_worker::schema::{MIGRATIONS, SchemaError, Status, migrate, status};

use crate::support::Sqlite;

#[test]
fn a_new_database_gets_every_migration_once() {
    let db = Sqlite::new();
    assert_eq!(migrate(&db), Ok(MIGRATIONS.len()));
    assert_eq!(migrate(&db), Ok(0));
    assert!(db.tables().iter().any(|t| t == "entries"));
}

#[test]
fn the_status_is_read_without_writing() {
    let db = Sqlite::new();
    assert_eq!(status(&db), Ok(Status::Absent));
    assert_eq!(db.tables(), Vec::<String>::new());
    migrate(&db).unwrap();
    assert_eq!(status(&db), Ok(Status::Current));
}

#[test]
fn a_failed_migration_keeps_none_of_its_changes() {
    let db = Sqlite::new();
    db.fail_on("CREATE TABLE wraps");
    assert!(matches!(migrate(&db), Err(SchemaError::Store(_))));
    assert_eq!(db.tables(), Vec::<String>::new(), "the tables created before the failure are gone");
}

#[test]
fn a_database_a_newer_service_migrated_is_left_alone() {
    let db = Sqlite::new();
    db.execute(
        "CREATE TABLE schema_version (id INTEGER PRIMARY KEY CHECK (id = 0), version INTEGER NOT NULL); INSERT INTO schema_version VALUES (0, 99);",
    );
    assert_eq!(migrate(&db), Err(SchemaError::Newer { found: 99 }));
    assert_eq!(status(&db), Err(SchemaError::Newer { found: 99 }));
    assert_eq!(db.tables(), ["schema_version"]);
}
