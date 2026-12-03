//! Request routes: the protocol version, the vault and the operation, read from and written to a
//! request's method and path.
//!
//! | Method | Path | Endpoint |
//! |--------|------|----------|
//! | `POST` | `/v1/vaults/<vault>/entries` | [`Endpoint::Append`] |
//! | `GET` | `/v1/vaults/<vault>/entries/<after>` | [`Endpoint::Read`] |
//! | `GET` | `/v1/vaults/<vault>/heads` | [`Endpoint::Heads`] |
//! | `POST` | `/v1/vaults/<vault>/heads` | [`Endpoint::PublishHead`] |
//! | `GET` | `/v1/vaults/<vault>/devices` | [`Endpoint::Devices`] |
//! | `PUT` | `/v1/vaults/<vault>/objects/<hash>` | [`Endpoint::PutObject`] |
//! | `GET` | `/v1/vaults/<vault>/objects/<hash>` | [`Endpoint::GetObject`] |
//! | `PUT` | `/v1/vaults/<vault>/wraps/<item>` | [`Endpoint::PutWrap`] |
//! | `GET` | `/v1/vaults/<vault>/wraps/<item>` | [`Endpoint::GetWrap`] |
//!
//! `<vault>` and `<item>` are 32 lowercase hexadecimal digits, `<hash>` is 64, and `<after>` is the
//! number of entries the client holds, in decimal without leading zeros. A path has no query and
//! no trailing slash. [`Route::parse`] accepts only this form, so a parsed route prints back as the
//! path it came from.

use std::fmt;

use crate::id::{ItemId, ObjectHash, VaultId};
use crate::text::parse_decimal;

/// The protocol version that [`Route::new`] writes.
pub const CURRENT_VERSION: u16 = 1;

/// The protocol versions [`Route::parse`] accepts. A relay serves the current version and the one
/// before it; a path with another version fails with [`RouteError::UnsupportedVersion`], which a
/// client reports as a request to update. A version that is not a decimal `u16` without leading
/// zeros, such as `v01` or `v65536`, fails with [`RouteError::NotFound`].
pub const SUPPORTED_VERSIONS: &[u16] = &[1];

/// The longest path [`Route::parse`] reads, in bytes. The longest route path is 120 bytes.
pub const MAX_PATH_LEN: usize = 256;

/// An HTTP method the protocol uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Method {
    /// `GET`.
    Get,
    /// `PUT`.
    Put,
    /// `POST`.
    Post,
}

impl Method {
    /// The method's name as HTTP writes it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Put => "PUT",
            Method::Post => "POST",
        }
    }

    /// The method named `name`, in uppercase as HTTP writes it, or `None` for another method.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "GET" => Some(Method::Get),
            "PUT" => Some(Method::Put),
            "POST" => Some(Method::Post),
            _ => None,
        }
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The operation a request asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Endpoint {
    /// Append an entry to the vault's log.
    Append,
    /// Read the entries after the ones the client holds.
    Read {
        /// The number of entries the client holds, which is the position, counted from 0, of the
        /// first entry the read returns; 0 reads from the start.
        after: u64,
    },
    /// Read the vault's published heads.
    Heads,
    /// Publish this device's signed head.
    PublishHead,
    /// Read the vault's device list.
    Devices,
    /// Upload a sealed object.
    PutObject(ObjectHash),
    /// Download a sealed object.
    GetObject(ObjectHash),
    /// Store the key wraps of an item.
    PutWrap(ItemId),
    /// Read the key wraps of an item.
    GetWrap(ItemId),
}

impl Endpoint {
    /// The method a request for this endpoint uses.
    pub const fn method(self) -> Method {
        match self {
            Endpoint::Append | Endpoint::PublishHead => Method::Post,
            Endpoint::PutObject(_) | Endpoint::PutWrap(_) => Method::Put,
            Endpoint::Read { .. } | Endpoint::Heads | Endpoint::Devices | Endpoint::GetObject(_) | Endpoint::GetWrap(_) => Method::Get,
        }
    }
}

/// A request's protocol version, vault and endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Route {
    /// The protocol version, from the path's first segment.
    pub version: u16,
    /// The vault the request is for.
    pub vault: VaultId,
    /// The operation.
    pub endpoint: Endpoint,
}

/// Why a method and path are not a route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteError {
    /// The path is longer than [`MAX_PATH_LEN`].
    TooLong,
    /// The path names no endpoint.
    NotFound,
    /// The path's protocol version is not in [`SUPPORTED_VERSIONS`].
    UnsupportedVersion(u16),
    /// The vault id is not 32 lowercase hexadecimal digits.
    BadVaultId,
    /// The entry count, object hash or item id in the path is not in its one text form.
    BadArgument,
    /// The endpoint exists, but not for this method.
    MethodNotAllowed,
}

impl fmt::Display for RouteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RouteError::TooLong => write!(f, "the path is longer than {MAX_PATH_LEN} bytes"),
            RouteError::NotFound => f.write_str("the path names no endpoint"),
            RouteError::UnsupportedVersion(v) => write!(f, "protocol version {v} is not supported"),
            RouteError::BadVaultId => f.write_str("the vault id is not 32 lowercase hexadecimal digits"),
            RouteError::BadArgument => f.write_str("the path's entry count, object hash or item id is malformed"),
            RouteError::MethodNotAllowed => f.write_str("the endpoint does not take this method"),
        }
    }
}

impl std::error::Error for RouteError {}

impl Route {
    /// A route in the current protocol version.
    pub const fn new(vault: VaultId, endpoint: Endpoint) -> Self {
        Self { version: CURRENT_VERSION, vault, endpoint }
    }

    /// The method a request for this route uses.
    pub const fn method(&self) -> Method {
        self.endpoint.method()
    }

    /// The request path for this route.
    pub fn path(&self) -> String {
        let mut out = String::new();
        // Writing to a `String` does not fail.
        let _ = self.write_path(&mut out);
        out
    }

    /// Writes the request path for this route to `out`.
    pub(crate) fn write_path(&self, out: &mut impl fmt::Write) -> fmt::Result {
        let Route { version, vault, endpoint } = self;
        write!(out, "/v{version}/vaults/{vault}/")?;
        match endpoint {
            Endpoint::Append => out.write_str("entries"),
            Endpoint::Read { after } => write!(out, "entries/{after}"),
            Endpoint::Heads | Endpoint::PublishHead => out.write_str("heads"),
            Endpoint::Devices => out.write_str("devices"),
            Endpoint::PutObject(hash) | Endpoint::GetObject(hash) => write!(out, "objects/{hash}"),
            Endpoint::PutWrap(item) | Endpoint::GetWrap(item) => write!(out, "wraps/{item}"),
        }
    }

    /// The route of a request with this method and path.
    ///
    /// The path is read from the start, and the first part that fails gives the error:
    ///
    /// 1. A path longer than [`MAX_PATH_LEN`] is [`RouteError::TooLong`].
    /// 2. A path that does not start with `/v`, a version and `/` is [`RouteError::NotFound`], and a
    ///    version outside [`SUPPORTED_VERSIONS`] is [`RouteError::UnsupportedVersion`].
    /// 3. A path without `vaults/` and a vault id followed by `/` is [`RouteError::NotFound`], and a
    ///    malformed vault id is [`RouteError::BadVaultId`].
    /// 4. A rest of the path that no route in the [module](self)'s table has is [`RouteError::NotFound`]. A
    ///    path a route has, sent with a method no route takes for it, is
    ///    [`RouteError::MethodNotAllowed`], and its argument is not read.
    /// 5. A malformed argument is [`RouteError::BadArgument`].
    ///
    /// So `GET /v2/foo/bar` is refused as an unsupported version and `GET /v1/vaults/XX/nonsense/a/b`
    /// as a bad vault id: a relay can refuse either before it reads the rest of the path.
    pub fn parse(method: Method, path: &str) -> Result<Self, RouteError> {
        if path.len() > MAX_PATH_LEN {
            return Err(RouteError::TooLong);
        }
        let rest = path.strip_prefix("/v").ok_or(RouteError::NotFound)?;
        let (version, rest) = rest.split_once('/').ok_or(RouteError::NotFound)?;
        let version = parse_decimal(version).and_then(|v| u16::try_from(v).ok()).ok_or(RouteError::NotFound)?;
        if !SUPPORTED_VERSIONS.contains(&version) {
            return Err(RouteError::UnsupportedVersion(version));
        }
        let rest = rest.strip_prefix("vaults/").ok_or(RouteError::NotFound)?;
        let (vault, rest) = rest.split_once('/').ok_or(RouteError::NotFound)?;
        let vault = VaultId::parse(vault).map_err(|_| RouteError::BadVaultId)?;
        let mut segments = rest.split('/');
        let (name, argument) = (segments.next(), segments.next());
        if segments.next().is_some() {
            return Err(RouteError::NotFound);
        }
        let endpoint = match (name, argument, method) {
            (Some("entries"), None, Method::Post) => Endpoint::Append,
            (Some("entries"), Some(after), Method::Get) => Endpoint::Read { after: parse_decimal(after).ok_or(RouteError::BadArgument)? },
            (Some("heads"), None, Method::Get) => Endpoint::Heads,
            (Some("heads"), None, Method::Post) => Endpoint::PublishHead,
            (Some("devices"), None, Method::Get) => Endpoint::Devices,
            (Some("objects"), Some(hash), Method::Put) => Endpoint::PutObject(ObjectHash::parse(hash).map_err(|_| RouteError::BadArgument)?),
            (Some("objects"), Some(hash), Method::Get) => Endpoint::GetObject(ObjectHash::parse(hash).map_err(|_| RouteError::BadArgument)?),
            (Some("wraps"), Some(item), Method::Put) => Endpoint::PutWrap(ItemId::parse(item).map_err(|_| RouteError::BadArgument)?),
            (Some("wraps"), Some(item), Method::Get) => Endpoint::GetWrap(ItemId::parse(item).map_err(|_| RouteError::BadArgument)?),
            (Some("entries"), _, _) | (Some("heads" | "devices"), None, _) | (Some("objects" | "wraps"), Some(_), _) => {
                return Err(RouteError::MethodNotAllowed);
            }
            _ => return Err(RouteError::NotFound),
        };
        Ok(Self { version, vault, endpoint })
    }
}
