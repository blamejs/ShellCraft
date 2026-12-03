//! The service's settings, read from the Worker's variables.
//!
//! | Variable | Value |
//! |----------|-------|
//! | `VAULT_ENVIRONMENT` | `prod` or `staging`: the environment id requests must be signed for |
//! | `VAULT_HOST` | the host, with its port when it has one, that requests must be signed for |
//!
//! A Durable Object whose settings are missing or invalid answers every request with 503.

use craft_vault_relay::{Environment, Verifier};

/// The variable that names the environment.
pub const ENVIRONMENT_VAR: &str = "VAULT_ENVIRONMENT";

/// The variable that names the host.
pub const HOST_VAR: &str = "VAULT_HOST";

/// The Durable Object namespace binding of the vaults.
pub const VAULTS_BINDING: &str = "VAULTS";

/// The environment whose id is `id`.
pub fn environment(id: &str) -> Option<Environment> {
    [Environment::Production, Environment::Staging].into_iter().find(|e| e.id() == id)
}

/// The verifier for requests signed for the environment whose id is `environment_id` and for
/// `host`, or `None` when either is not a valid setting.
pub fn verifier(environment_id: &str, host: &str) -> Option<Verifier> {
    Verifier::new(environment(environment_id)?, host).ok()
}
