#![cfg(windows)]

use std::future::{Future, poll_fn};
use std::io;
use std::task::Poll;
use std::time::Duration;

use shellcraft_windows_pipe::async_io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use shellcraft_windows_pipe::{AttachmentListener, BufResult, DaemonEndpoint, Endpoint, Runtime, connect, connect_daemon};

const OWNER_SID: &str = "S-1-5-21-101-102-103-1001";

#[test]
fn discovery_names_must_be_local_shellcraft_attachment_endpoints() {
    for malformed in [
        r"\\another-host\pipe\shellcraft-session-S-1-5-21-101.00000000000000000000000000000000", // format-tag-ok: rejected Windows pipe address
        r"\\.\pipe\another-application-S-1-5-21-101.00000000000000000000000000000000",
        r"\\.\pipe\shellcraft-session-S-1-5-21-.00000000000000000000000000000000", // format-tag-ok: rejected Windows pipe address
        r"\\.\pipe\shellcraft-session-S-1-5-21-101.0000000000000000000000000000000x", // format-tag-ok: rejected Windows pipe address
    ] {
        assert!(Endpoint::parse(malformed).is_err(), "{malformed}");
    }
    let long_sid = format!("S-1-5-{}", "0".repeat(256));
    let too_long = format!(r"\\.\pipe\shellcraft-session-{long_sid}.00000000000000000000000000000000"); // format-tag-ok: rejected Windows pipe address
    assert!(Endpoint::parse(&too_long).is_err());
}

#[test]
fn duplex_attachment_can_resume_after_a_cancelled_read_and_reports_peer_close() {
    Runtime::new().unwrap().block_on(async {
        let listener = AttachmentListener::bind(OWNER_SID).unwrap();
        let endpoint = Endpoint::parse(listener.endpoint().as_str()).unwrap();
        assert_eq!(&endpoint, listener.endpoint());
        let mut client = connect(&endpoint, None).await.unwrap();
        let mut server = listener.accept(None).await.unwrap();

        let BufResult(sent, _) = client.write_all(b"request").await;
        sent.unwrap();
        let BufResult(received, data) = server.read_exact(Vec::with_capacity(7)).await;
        received.unwrap();
        assert_eq!(data, b"request");

        let BufResult(sent, _) = server.write_all(b"reply").await;
        sent.unwrap();
        let BufResult(received, data) = client.read_exact(Vec::with_capacity(5)).await;
        received.unwrap();
        assert_eq!(data, b"reply");

        cancel_pending(server.read_exact(Vec::with_capacity(1))).await;
        let BufResult(sent, _) = client.write_all(b"x").await;
        sent.unwrap();
        let BufResult(received, byte) = server.read_exact(Vec::with_capacity(1)).await;
        received.unwrap();
        assert_eq!(byte, b"x");

        drop(client);
        let BufResult(closed, _) = server.read(Vec::with_capacity(1)).await;
        assert!(matches!(closed, Ok(0)) || closed.is_err_and(|err| err.kind() == io::ErrorKind::BrokenPipe));
    });
}

#[test]
fn timed_out_accept_is_replaced_by_a_fresh_attachment_name() {
    Runtime::new().unwrap().block_on(async {
        let abandoned = AttachmentListener::bind(OWNER_SID).unwrap();
        let old_name = abandoned.endpoint().clone();
        let error = abandoned.accept(Duration::ZERO).await.err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);

        let cancelled = AttachmentListener::bind(OWNER_SID).unwrap();
        let cancelled_name = cancelled.endpoint().clone();
        cancel_pending(cancelled.accept(None)).await;
        let fresh = AttachmentListener::bind(OWNER_SID).unwrap();
        assert_ne!(fresh.endpoint(), &old_name);
        assert_ne!(fresh.endpoint(), &cancelled_name);
        let client = connect(fresh.endpoint(), None).await.unwrap();
        let server = fresh.accept(None).await.unwrap();
        drop((client, server));
    });
}

#[test]
fn daemon_bootstrap_opens_only_a_validated_local_discovery_name() {
    use std::fs::File;
    use std::os::windows::io::OwnedHandle;

    use compio::driver::{ToSharedFd, op::ConnectNamedPipe};
    use compio::runtime::fd::AsyncFd;
    use interprocess::os::windows::named_pipe::{PipeListenerOptions, pipe_mode::Bytes};
    use interprocess::os::windows::security_descriptor::SecurityDescriptor;
    use widestring::U16CString;

    assert!(DaemonEndpoint::parse(r"\\another-host\pipe\craft-shellcraftd-00000000-0000-0000-0000-000000000000").is_err());
    assert!(DaemonEndpoint::parse("craft-shellcraftd-00").is_err());

    Runtime::new().unwrap().block_on(async {
        let name = format!("craft-shellcraftd-00000000-0000-0000-0000-{:012x}", std::process::id());
        let daemon = DaemonEndpoint::parse(&name).unwrap();
        let path = format!(r"\\.\pipe\{name}");
        let acl = U16CString::from_str("D:P(A;;GA;;;OW)(A;;GA;;;SY)").unwrap();
        let mut options = PipeListenerOptions::new().path(path.as_str());
        options.security_descriptor = Some(SecurityDescriptor::deserialize(acl.as_ucstr()).unwrap());
        options.accept_remote = false;
        // Use the same overlapped server-handle factory as the session listener.
        let listener = options.create_duplex::<Bytes>().unwrap();
        let owned: OwnedHandle = listener.into();
        let mut server = AsyncFd::new(File::from(owned)).unwrap();
        let mut client = connect_daemon(&daemon, None).await.unwrap();
        let op = ConnectNamedPipe::new(server.to_shared_fd());
        compio::runtime::submit(op).await.0.unwrap();

        let BufResult(sent, _) = server.write_all(b"ready").await;
        sent.unwrap();
        let BufResult(received, data) = client.read_exact(Vec::with_capacity(5)).await;
        received.unwrap();
        assert_eq!(data, b"ready");
    });
}

async fn cancel_pending(operation: impl Future) {
    let mut operation = std::pin::pin!(operation);
    poll_fn(|context| {
        assert!(operation.as_mut().poll(context).is_pending(), "idle I/O should stay pending without a peer");
        Poll::Ready(())
    })
    .await;
}
