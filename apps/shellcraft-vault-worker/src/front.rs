//! The front Worker's checks: the body's declared size, the method, and the route with its
//! protocol version and vault id. A request that passes goes to its vault's Durable Object, which
//! checks everything else; one that fails gets its [`Refusal`] without reaching it.
//!
//! The checks read only the request line and the `Content-Length` header, allocate nothing for a
//! request that passes, and run in time linear in the path's length, which is at most
//! [`craft_vault_relay::route::MAX_PATH_LEN`] bytes.

use craft_vault_relay::auth::MAX_BODY_LEN;
use craft_vault_relay::{Method, Route, RouteError};

/// Why the front Worker refused a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// The HTTP status.
    pub status: u16,
    /// The reason, sent as the response's text body.
    pub message: String,
}

impl Refusal {
    fn new(status: u16, message: impl ToString) -> Self {
        Self { status, message: message.to_string() }
    }
}

/// The route of a request with `method`, `path`, a query when `has_query`, and the
/// `Content-Length` header `content_length`, or why it is refused, checked in this order:
///
/// 1. A `Content-Length` that is not a decimal number gets 400, and one over
///    [`MAX_BODY_LEN`] gets 413.
/// 2. A method the protocol does not use gets 405.
/// 3. A path with a query gets 404.
/// 4. A path that is not a route gets its [`RouteError`]'s status ([`route_status`]).
pub fn admit(method: &str, path: &str, has_query: bool, content_length: Option<&str>) -> Result<Route, Refusal> {
    if let Some(value) = content_length {
        let len = (!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())).then(|| value.parse::<u64>().unwrap_or(u64::MAX));
        match len {
            None => return Err(Refusal::new(400, "the Content-Length header is not a decimal number")),
            Some(len) if len > MAX_BODY_LEN as u64 => return Err(Refusal::new(413, format!("the body is longer than {MAX_BODY_LEN} bytes"))),
            Some(_) => {}
        }
    }
    let method = Method::parse(method).ok_or_else(|| Refusal::new(405, "the service takes GET, PUT and POST"))?;
    if has_query {
        return Err(Refusal::new(404, "a path with a query names no endpoint"));
    }
    Route::parse(method, path).map_err(|error| Refusal::new(route_status(error), error))
}

/// The HTTP status for a path that is not a route: 414 for a path that is too long, 404 for a
/// path that names no endpoint, 400 for an unsupported protocol version or a malformed id or
/// argument, and 405 for a method the endpoint does not take.
pub const fn route_status(error: RouteError) -> u16 {
    match error {
        RouteError::TooLong => 414,
        RouteError::NotFound => 404,
        RouteError::UnsupportedVersion(_) | RouteError::BadVaultId | RouteError::BadArgument => 400,
        RouteError::MethodNotAllowed => 405,
    }
}
