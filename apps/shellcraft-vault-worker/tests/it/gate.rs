//! A vault's object holds a bounded number of requests at once.

use shellcraft_vault_worker::gate::{Gate, MAX_WAITING};

#[test]
fn the_request_past_the_bound_is_refused_until_one_leaves() {
    let gate = Gate::new();
    let mut passes: Vec<_> = (0..MAX_WAITING).map(|_| gate.enter().unwrap()).collect();
    assert!(gate.enter().is_none());
    passes.pop();
    assert!(gate.enter().is_some(), "a request leaving makes room");
    drop(passes);
    assert_eq!(gate.inside(), 0);
}
