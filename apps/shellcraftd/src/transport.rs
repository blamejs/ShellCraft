//! Native local sockets for the daemon's command channel.

use std::io;

use craft_ipc::{Endpoint, RuntimeDir};

#[cfg(unix)]
pub(crate) use unix::Listener;
#[cfg(windows)]
pub(crate) use windows::Listener;

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use tokio::net::{UnixListener, UnixStream};

    use super::*;
    use shellcraft_daemon_client::DAEMON_ID;

    pub(crate) struct Peer(pub(crate) UnixStream);

    pub(crate) struct Listener {
        socket: UnixListener,
        path: PathBuf,
        endpoint: Endpoint,
    }

    impl Listener {
        /// The discovery worker binds the socket and sets its permissions before publication.
        pub(crate) fn bind(runtime: &RuntimeDir) -> io::Result<Self> {
            let pid = std::process::id();
            let path = runtime.socket_file(DAEMON_ID, pid);
            let endpoint = runtime.unix_endpoint(DAEMON_ID, pid).map_err(io::Error::other)?;
            let socket = UnixListener::bind(&path)?;
            let listener = Self { socket, path, endpoint };
            std::fs::set_permissions(&listener.path, std::fs::Permissions::from_mode(0o600))?;
            Ok(listener)
        }

        pub(crate) fn endpoint(&self) -> Endpoint {
            self.endpoint.clone()
        }

        pub(crate) async fn accept(&self) -> io::Result<Peer> {
            loop {
                let (stream, _) = self.socket.accept().await?;
                if stream.peer_cred().is_ok_and(|peer| peer.uid() == rustix::process::geteuid().as_raw()) {
                    return Ok(Peer(stream));
                }
            }
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            // Startup errors and normal shutdown drop the listener on the discovery worker.
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(windows)]
mod windows {
    use interprocess::local_socket::tokio::{Listener as PipeListener, Stream};
    use interprocess::local_socket::traits::tokio::Listener as _;
    use interprocess::local_socket::{GenericNamespaced, ListenerOptions, ToNsName};
    use interprocess::os::windows::local_socket::ListenerOptionsExt;
    use interprocess::os::windows::security_descriptor::SecurityDescriptor;
    use widestring::U16CString;

    use super::*;

    pub(crate) struct Peer(pub(crate) Stream);

    impl Drop for Peer {
        fn drop(&mut self) {
            // Discard unread bytes on close so a background flush cannot retain
            // the pipe after the reply deadline or cancellation.
            let Stream::NamedPipe(pipe) = &self.0;
            pipe.inner().assume_flushed();
        }
    }

    pub(crate) struct Listener {
        pipe: PipeListener,
        name: String,
    }

    impl Listener {
        pub(crate) fn bind(_runtime: &RuntimeDir) -> io::Result<Self> {
            let name = format!("craft-shellcraftd-{}", craft_ipc::random_uuid().map_err(io::Error::other)?);
            let address = name.as_str().to_ns_name::<GenericNamespaced>()?;
            let access = U16CString::from_str("D:P(A;;GA;;;OW)(A;;GA;;;SY)").map_err(io::Error::other)?;
            let descriptor = SecurityDescriptor::deserialize(access.as_ucstr())?;
            let pipe = ListenerOptions::new().name(address).security_descriptor(descriptor).create_tokio()?;
            Ok(Self { pipe, name })
        }

        pub(crate) fn endpoint(&self) -> Endpoint {
            Endpoint::Pipe { name: self.name.clone() }
        }

        pub(crate) async fn accept(&self) -> io::Result<Peer> {
            self.pipe.accept().await.map(Peer)
        }
    }
}
