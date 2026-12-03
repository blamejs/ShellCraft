use craft_vault_relay::route::{MAX_PATH_LEN, SUPPORTED_VERSIONS};
use craft_vault_relay::{Method, Route, RouteError};

use crate::every_route;

const METHODS: [Method; 3] = [Method::Get, Method::Put, Method::Post];

#[test]
fn every_route_reads_back_from_its_path() {
    for route in every_route() {
        let path = route.path();
        assert!(path.len() <= MAX_PATH_LEN, "{path} is longer than the parser reads");
        assert_eq!(Route::parse(route.method(), &path), Ok(route), "{path}");
        assert_eq!(Method::parse(route.method().as_str()), Some(route.method()));
    }
}

#[test]
fn a_route_is_refused_for_every_other_method() {
    for route in every_route() {
        let path = route.path();
        for method in METHODS.into_iter().filter(|m| *m != route.method()) {
            // `heads` takes both GET and POST, as two endpoints.
            if let Ok(other) = Route::parse(method, &path) {
                assert_ne!(other.endpoint, route.endpoint, "{method} {path}");
                continue;
            }
            assert_eq!(Route::parse(method, &path), Err(RouteError::MethodNotAllowed), "{method} {path}");
        }
    }
}

#[test]
fn only_the_one_written_form_of_a_path_is_read() {
    let vault = "a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7";
    let item = "3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c";
    let other_spellings = [
        (Method::Get, format!("/v1/vaults/{}/devices", vault.to_uppercase())),
        (Method::Get, format!("/v1/vaults/{vault}/wraps/{}", item.to_uppercase())),
        (Method::Get, format!("/v1/vaults/{vault}/entries/07")),
        (Method::Get, format!("/v1/vaults/{vault}/entries/+7")),
        (Method::Get, format!("/v1/vaults/{vault}/entries/18446744073709551616")),
        (Method::Get, format!("/v1/vaults/{vault}/devices/")),
        (Method::Get, format!("/v1/vaults/{vault}//devices")),
        (Method::Get, format!("/v1/vaults/{vault}/devices?all=1")),
        (Method::Get, format!("/v01/vaults/{vault}/devices")),
        (Method::Get, format!("v1/vaults/{vault}/devices")),
        (Method::Get, format!("/v1/vaults/{}/devices", &vault[1..])),
        (Method::Get, format!("/v1/vaults/{vault}0/devices")),
        (Method::Get, format!("/v1/Vaults/{vault}/devices")),
        (Method::Post, format!("/v1/vaults/{vault}/entries/../entries")),
    ];
    for (method, path) in other_spellings {
        assert!(Route::parse(method, &path).is_err(), "{method} {path} was read");
    }
    assert!(Route::parse(Method::Get, &format!("/v1/vaults/{vault}/devices")).is_ok(), "the written form is read");
}

#[test]
fn an_unsupported_version_is_reported_as_one() {
    let vault = "a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7";
    let newer = SUPPORTED_VERSIONS.iter().max().map_or(1, |v| v + 1);
    for version in [0, newer] {
        let path = format!("/v{version}/vaults/{vault}/devices");
        assert_eq!(Route::parse(Method::Get, &path), Err(RouteError::UnsupportedVersion(version)), "{path}");
    }
    // A version no `u16` holds is not a version.
    assert_eq!(Route::parse(Method::Get, &format!("/v65536/vaults/{vault}/devices")), Err(RouteError::NotFound));
}

#[test]
fn the_first_part_of_a_path_that_fails_gives_the_error() {
    let vault = "a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7";
    let cases = [
        (Method::Get, "/v2/foo/bar".to_owned(), RouteError::UnsupportedVersion(2)),
        (Method::Get, "/v1/vaults/XX/nonsense/a/b".to_owned(), RouteError::BadVaultId),
        (Method::Get, "/v1/foo/bar".to_owned(), RouteError::NotFound),
        (Method::Get, format!("/v1/vaults/{vault}/nonsense"), RouteError::NotFound),
        (Method::Get, format!("/v1/vaults/{vault}/heads/zz"), RouteError::NotFound),
        (Method::Get, format!("/v1/vaults/{vault}/objects"), RouteError::NotFound),
        (Method::Put, format!("/v1/vaults/{vault}/entries/zz"), RouteError::MethodNotAllowed),
        (Method::Post, format!("/v1/vaults/{vault}/wraps/zz"), RouteError::MethodNotAllowed),
        (Method::Get, format!("/v1/vaults/{vault}/entries/zz"), RouteError::BadArgument),
    ];
    for (method, path, error) in cases {
        assert_eq!(Route::parse(method, &path), Err(error), "{method} {path}");
    }
}

#[test]
fn a_path_over_the_limit_is_refused_before_it_is_read() {
    let vault = "a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7";
    let prefix = format!("/v1/vaults/{vault}/entries/");
    let long = format!("{prefix}{}", "9".repeat(MAX_PATH_LEN + 1 - prefix.len()));
    assert_eq!(Route::parse(Method::Get, &long), Err(RouteError::TooLong));
    assert_eq!(Route::parse(Method::Get, &long[..MAX_PATH_LEN]), Err(RouteError::BadArgument), "at the limit the path is read");
}
