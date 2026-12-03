//! The SQL database a vault's store runs on.
//!
//! [`Database`] is what [`crate::store::SqlStore`] needs from SQLite: statements with positional
//! parameters, rows of integers and blobs, and synchronous transactions. In the service it is the
//! Durable Object's SQLite storage; the tests run it on SQLite in memory.

use craft_vault_relay::StoreError;

/// The largest integer the store writes. The Durable Object's SQLite storage passes integers
/// through JavaScript numbers, which hold integers exactly only up to 2^53 - 1, so larger values,
/// such as request counters, are stored as 8-byte blobs instead.
pub const MAX_INTEGER: i64 = (1 << 53) - 1;

/// A statement's parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Param<'a> {
    /// An integer from 0 to [`MAX_INTEGER`].
    Integer(i64),
    /// Bytes.
    Blob(&'a [u8]),
}

/// A column of a row read from the database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// SQL `NULL`.
    Null,
    /// An integer.
    Integer(i64),
    /// Bytes.
    Blob(Vec<u8>),
}

impl Value {
    /// The integer, or [`StoreError`] for another kind of value.
    pub fn integer(&self) -> Result<i64, StoreError> {
        match self {
            Value::Integer(n) => Ok(*n),
            _ => Err(StoreError),
        }
    }

    /// The bytes, or [`StoreError`] for another kind of value.
    pub fn blob(&self) -> Result<&[u8], StoreError> {
        match self {
            Value::Blob(bytes) => Ok(bytes),
            _ => Err(StoreError),
        }
    }

    /// The bytes, or [`StoreError`] for another kind of value.
    pub fn into_blob(self) -> Result<Vec<u8>, StoreError> {
        match self {
            Value::Blob(bytes) => Ok(bytes),
            _ => Err(StoreError),
        }
    }
}

/// A SQLite database.
pub trait Database {
    /// Runs one statement with `params` bound to its `?` placeholders in order, and returns its
    /// rows, each as its columns in order.
    fn query(&self, sql: &str, params: &[Param<'_>]) -> Result<Vec<Vec<Value>>, StoreError>;

    /// Runs `op` as one transaction: its changes are kept when it returns `Ok`, and all of them
    /// are undone when it returns `Err`. `op` runs synchronously, so no other request runs
    /// between its statements.
    fn transaction<T>(&self, op: impl FnOnce() -> Result<T, StoreError>) -> Result<T, StoreError>;
}

impl<D: Database> Database for &D {
    fn query(&self, sql: &str, params: &[Param<'_>]) -> Result<Vec<Vec<Value>>, StoreError> {
        (**self).query(sql, params)
    }

    fn transaction<T>(&self, op: impl FnOnce() -> Result<T, StoreError>) -> Result<T, StoreError> {
        (**self).transaction(op)
    }
}
