mod auth;
mod hostile;
// Their helpers unwrap outside `#[test]` functions, which clippy allows only under `cfg(test)`.
#[cfg(test)]
mod relay;
mod route;
#[cfg(test)]
mod support;

use craft_vault_relay::{Endpoint, ItemId, ObjectHash, Route, VaultId};

/// One route of every endpoint.
fn every_route() -> Vec<Route> {
    let vault = VaultId::from_bytes([0xa7; 16]);
    let hash = ObjectHash::of(b"sealed object");
    let item = ItemId::from_bytes([0x3c; 16]);
    [
        Endpoint::Append,
        Endpoint::Read { after: 0 },
        Endpoint::Read { after: u64::MAX },
        Endpoint::Heads,
        Endpoint::PublishHead,
        Endpoint::Devices,
        Endpoint::PutObject(hash),
        Endpoint::GetObject(hash),
        Endpoint::PutWrap(item),
        Endpoint::GetWrap(item),
    ]
    .into_iter()
    .map(|endpoint| Route::new(vault, endpoint))
    .collect()
}
