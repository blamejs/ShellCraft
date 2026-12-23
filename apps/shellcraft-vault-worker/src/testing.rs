//! The routes the `runtime-testing` feature adds, which `cargo xtask worker-runtime` drives the
//! Worker with in the local Workers runtime. A build without the feature does not have them. A build
//! with it also exports `runtime_testing_build`, by which `cargo xtask worker-modules` refuses it.
//!
//! | Method | Path | Probe |
//! |--------|------|-------|
//! | `POST` | `/testing/<vault>/create` | [`Probe::Create`] |
//! | `POST` | `/testing/<vault>/rollback` | [`Probe::Rollback`] |

use craft_vault_relay::VaultId;

/// The path prefix of the test routes.
pub const PREFIX: &str = "/testing/";

/// The table [`Probe::Rollback`] creates in a transaction that then fails.
pub const ROLLBACK_TABLE: &str = "rollback_probe";

/// What a test route asks the vault's object to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    /// Create the vault with the body as its first entry, and answer with the log's head.
    Create,
    /// Run a transaction that creates [`ROLLBACK_TABLE`] and then fails, and answer with whether
    /// the table is left behind.
    Rollback,
}

/// The vault and probe of a request with `method` and `path`, or `None` when the path is not a
/// test route.
pub fn parse(method: &str, path: &str) -> Option<(VaultId, Probe)> {
    let (vault, action) = path.strip_prefix(PREFIX)?.split_once('/')?;
    let probe = match (method, action) {
        ("POST", "create") => Probe::Create,
        ("POST", "rollback") => Probe::Rollback,
        _ => return None,
    };
    Some((VaultId::parse(vault).ok()?, probe))
}
