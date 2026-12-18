//! The front Worker passes only requests with a body within the bound, a protocol method and a
//! route, and gives each refusal its own status.

use craft_vault_relay::auth::MAX_BODY_LEN;
use craft_vault_relay::{Endpoint, Route, VaultId};
use shellcraft_vault_worker::front::admit;

const PATH: &str = "/v1/vaults/0123456789abcdef0123456789abcdef/entries";

fn status(method: &str, path: &str, has_query: bool, length: Option<&str>) -> u16 {
    admit(method, path, has_query, length).map_or_else(|refusal| refusal.status, |_| 200)
}

#[test]
fn a_route_within_the_bound_passes() {
    let vault = VaultId::parse("0123456789abcdef0123456789abcdef").unwrap();
    assert_eq!(admit("POST", PATH, false, Some(&MAX_BODY_LEN.to_string())), Ok(Route::new(vault, Endpoint::Append)));
    assert_eq!(status("POST", PATH, false, None), 200, "a body without a declared length is bounded where it is read");
}

#[test]
fn a_declared_body_over_the_bound_is_refused_before_the_route() {
    let over = (MAX_BODY_LEN + 1).to_string();
    assert_eq!(status("POST", PATH, false, Some(&over)), 413);
    assert_eq!(status("POST", "/nonsense", false, Some(&over)), 413);
    assert_eq!(status("POST", PATH, false, Some("99999999999999999999999")), 413, "a length past u64");
}

#[test]
fn a_length_that_is_not_a_decimal_number_is_refused() {
    for length in ["", "+5", "-1", "1e3", " 5", "0x10"] {
        assert_eq!(status("POST", PATH, false, Some(length)), 400, "{length:?}");
    }
}

#[test]
fn methods_queries_and_paths_get_their_own_status() {
    assert_eq!(status("DELETE", PATH, false, None), 405);
    assert_eq!(status("post", PATH, false, None), 405, "methods are uppercase");
    assert_eq!(status("POST", PATH, true, None), 404);
    assert_eq!(status("GET", PATH, false, None), 405, "the endpoint does not take GET without a position");
    assert_eq!(status("POST", "/v2/vaults/0123456789abcdef0123456789abcdef/entries", false, None), 400);
    assert_eq!(status("POST", "/v1/vaults/0123456789ABCDEF0123456789ABCDEF/entries", false, None), 400);
    assert_eq!(status("GET", "/v1/vaults/0123456789abcdef0123456789abcdef/entries/01", false, None), 400);
    assert_eq!(status("GET", "/v1/other", false, None), 404);
    assert_eq!(status("GET", &format!("/v1/{}", "a".repeat(300)), false, None), 414);
}
