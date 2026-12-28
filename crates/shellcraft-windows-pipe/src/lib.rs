//! Windows-only duplex transport for one authenticated session attachment.
#![cfg(windows)]

use std::fs::File;
use std::io;
use std::os::windows::io::OwnedHandle;
use std::time::Duration;

use compio::driver::{ToSharedFd, op::ConnectNamedPipe};
use compio::fs::named_pipe::ClientOptions;
use compio::runtime::{fd::AsyncFd, submit};
use compio::time::timeout;
use interprocess::os::windows::named_pipe::{PipeListenerOptions, pipe_mode::Bytes};
use interprocess::os::windows::security_descriptor::SecurityDescriptor;
use widestring::U16CString;
use windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;

pub use compio::BufResult;
pub use compio::fs::named_pipe::NamedPipeClient as ClientPipe;
pub use compio::io as async_io;
pub use compio::runtime::Runtime;

/// The accepted end of a duplex attachment pipe.
pub type ServerPipe = AsyncFd<File>;

const PREFIX: &str = r"\\.\pipe\shellcraft-session-"; // format-tag-ok: temporary Windows pipe address
const DAEMON_PREFIX: &str = "craft-shellcraftd-";
const MAX_ENDPOINT_LEN: usize = 256;
const OWNER_ACL: &str = "D:P(A;;GA;;;OW)(A;;GA;;;SY)";

/// A local ShellCraft endpoint name obtained from authenticated discovery.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Endpoint(String);

impl Endpoint {
    /// Validates the address before passing it to the local Windows pipe API.
    ///
    /// Address validation does not authenticate the server. Obtain this name from the trusted
    /// session control channel.
    pub fn parse(name: &str) -> io::Result<Self> {
        let Some((sid, nonce)) = name.strip_prefix(PREFIX).and_then(|suffix| suffix.rsplit_once('.')) else {
            return Err(invalid_endpoint());
        };
        if name.len() > MAX_ENDPOINT_LEN || !is_sid(sid) || nonce.len() != 32 || !nonce.bytes().all(is_lower_hex) {
            return Err(invalid_endpoint());
        }
        Ok(Self(name.to_owned()))
    }

    /// The address to send over the authenticated session control channel.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The Windows daemon bootstrap pipe from authenticated discovery.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DaemonEndpoint(String);

impl DaemonEndpoint {
    /// Validates the daemon's unqualified discovery name and builds its local address.
    pub fn parse(name: &str) -> io::Result<Self> {
        let Some(id) = name.strip_prefix(DAEMON_PREFIX) else {
            return Err(invalid_endpoint());
        };
        if id.len() != 36
            || !id.bytes().enumerate().all(|(index, byte)| match index {
                8 | 13 | 18 | 23 => byte == b'-',
                _ => byte.is_ascii_hexdigit(),
            })
        {
            return Err(invalid_endpoint());
        }
        Ok(Self(format!(r"\\.\pipe\{name}")))
    }
}

/// A listening endpoint reserved for one attachment.
pub struct AttachmentListener {
    endpoint: Endpoint,
    pipe: ServerPipe,
}

impl AttachmentListener {
    /// Binds a new endpoint on the current Compio worker.
    ///
    /// Pass the host's verified Windows user SID for endpoint naming. Windows assigns the
    /// object's owner and applies the owner/SYSTEM ACL during creation.
    pub fn bind(owner_sid: &str) -> io::Result<Self> {
        require_runtime()?;
        if !is_sid(owner_sid) || PREFIX.len() + owner_sid.len() + 33 > MAX_ENDPOINT_LEN {
            return Err(invalid_endpoint());
        }
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|err| io::Error::other(err.to_string()))?;
        let endpoint = Endpoint(format!("{PREFIX}{owner_sid}.{:032x}", u128::from_le_bytes(nonce)));

        let acl = U16CString::from_str(OWNER_ACL).map_err(io::Error::other)?;
        let mut options = PipeListenerOptions::new().path(endpoint.as_str());
        options.security_descriptor = Some(SecurityDescriptor::deserialize(acl.as_ucstr())?);
        options.accept_remote = false;
        // The pinned Interprocess listener creates its server handle with FILE_FLAG_OVERLAPPED.
        // Moving that handle into AsyncFd preserves its mode for the IOCP worker.
        let listener = options.create_duplex::<Bytes>()?;
        let owned: OwnedHandle = listener.into();
        let pipe = AsyncFd::new(File::from(owned))?;
        Ok(Self { endpoint, pipe })
    }

    /// The reserved address to advertise to the authorized client.
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Accepts the attachment once, on the same Compio worker that bound it.
    ///
    /// Pass `None` to await the client without a time limit.
    /// The listener closes if the operation fails, times out, or its future is dropped. Bind a
    /// fresh endpoint for another attachment.
    pub async fn accept(self, deadline: impl Into<Option<Duration>>) -> io::Result<ServerPipe> {
        require_runtime()?;
        let operation = ConnectNamedPipe::new(self.pipe.to_shared_fd());
        with_deadline(deadline, async { submit(operation).await.0 }).await?;
        Ok(self.pipe)
    }
}

/// Opens the authenticated local endpoint once on the current Compio worker.
/// Pass `None` to await completion without a time limit.
pub async fn connect(endpoint: &Endpoint, deadline: impl Into<Option<Duration>>) -> io::Result<ClientPipe> {
    open(endpoint.as_str(), deadline).await
}

/// Opens the authenticated daemon bootstrap pipe once on the current Compio worker.
/// Pass `None` to await completion without a time limit.
pub async fn connect_daemon(endpoint: &DaemonEndpoint, deadline: impl Into<Option<Duration>>) -> io::Result<ClientPipe> {
    open(&endpoint.0, deadline).await
}

async fn open(address: &str, deadline: impl Into<Option<Duration>>) -> io::Result<ClientPipe> {
    require_runtime()?;
    let mut options = ClientOptions::new();
    options.security_qos_flags(SECURITY_IDENTIFICATION);
    with_deadline(deadline, options.open(address)).await
}

async fn with_deadline<T>(deadline: impl Into<Option<Duration>>, operation: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    match deadline.into() {
        Some(limit) => timeout(limit, operation).await.map_err(|_| io::ErrorKind::TimedOut)?,
        None => operation.await,
    }
}

fn require_runtime() -> io::Result<()> {
    Runtime::try_with_current(|_| ()).map_err(|_| io::Error::other("Windows session pipes require a Compio worker"))
}

fn is_sid(sid: &str) -> bool {
    let Some(fields) = sid.strip_prefix("S-1-") else {
        return false;
    };
    let Some((authority, subauthorities)) = fields.split_once('-') else {
        return false;
    };
    is_decimal(authority) && subauthorities.split('-').all(is_decimal)
}

fn is_decimal(field: &str) -> bool {
    !field.is_empty() && field.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_lower_hex(byte: u8) -> bool {
    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
}

fn invalid_endpoint() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid Windows session pipe endpoint")
}
