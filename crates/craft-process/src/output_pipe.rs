//! Interruptible output reads used by the process supervisor.

#[cfg(unix)]
pub(crate) use imp::stop_signal;
pub(crate) use imp::{Pipe, Stop, prepare};
#[cfg(windows)]
pub(crate) use imp::{pair, stdin_pair, until_stopped};

/// Reads into the capture loop's reusable buffer. Overlapped I/O takes ownership of the
/// buffer until completion. It returns that same buffer instead of copying into a second one.
pub(crate) trait ReadOutput {
    fn read_output(&mut self, buffer: &mut Vec<u8>) -> std::io::Result<usize>;
}

impl<R: std::io::Read> ReadOutput for R {
    fn read_output(&mut self, buffer: &mut Vec<u8>) -> std::io::Result<usize> {
        self.read(buffer)
    }
}

#[cfg(any(unix, windows))]
fn stopped() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::ConnectionAborted, "process output capture stopped")
}

#[cfg(unix)]
mod imp {
    use std::fs::File;
    use std::io::{self, Read};
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;

    use rustix::event::{PollFd, PollFlags, poll};
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
    use rustix::io::Errno;

    pub(crate) type Pipe = File;

    /// Dropping the stop handle wakes the pending read, even if a fork still holds a duplicate.
    pub(crate) struct Stop(UnixStream);

    impl Drop for Stop {
        fn drop(&mut self) {
            // A socket shutdown signals the peer before every descriptor for this end is closed.
            let _ = self.0.shutdown(Shutdown::Write);
        }
    }

    pub(crate) fn stop_signal() -> io::Result<(UnixStream, Stop)> {
        let (wake, stop) = UnixStream::pair()?;
        Ok((wake, Stop(stop)))
    }

    pub(crate) fn prepare(pipe: Pipe) -> io::Result<(Prepared, Stop)> {
        fcntl_setfl(&pipe, fcntl_getfl(&pipe)? | OFlags::NONBLOCK)?;
        let (wake, stop) = stop_signal()?;
        Ok((Prepared { pipe, wake }, stop))
    }

    pub(crate) struct Prepared {
        pipe: Pipe,
        wake: UnixStream,
    }

    impl Prepared {
        pub(crate) fn open(self) -> io::Result<impl super::ReadOutput> {
            Ok(self)
        }
    }

    impl Read for Prepared {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if buffer.is_empty() {
                return Ok(0);
            }
            loop {
                let mut fds = [PollFd::new(&self.pipe, PollFlags::IN), PollFd::new(&self.wake, PollFlags::IN)];
                match poll(&mut fds, None) {
                    Err(Errno::INTR) => continue,
                    Err(error) => return Err(error.into()),
                    Ok(_) => {}
                }
                if !fds[1].revents().is_empty() {
                    return Err(super::stopped());
                }
                match self.pipe.read(buffer) {
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                    result => return result,
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use std::io::Write;
        use std::os::fd::OwnedFd;

        use super::*;
        use crate::output_pipe::ReadOutput;

        #[test]
        fn stopping_before_open_wins_over_output_with_a_duplicate_wake_writer() -> io::Result<()> {
            let (reader, mut writer) = io::pipe()?;
            let (prepared, stop) = prepare(File::from(OwnedFd::from(reader)))?;
            let fork_copy = stop.0.try_clone()?;
            writer.write_all(b"buffered child output")?;
            drop(stop);

            let mut reader = prepared.open()?;
            assert_eq!(reader.read_output(&mut vec![0; 32]).unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
            drop(fork_copy);
            Ok(())
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::fs::{File, OpenOptions};
    use std::future::{Future, poll_fn};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::OwnedHandle;
    use std::pin::{Pin, pin};
    use std::task::Poll;

    use compio::BufResult;
    use compio::driver::{ToSharedFd, op::ConnectNamedPipe};
    use compio::io::AsyncRead;
    use compio::runtime::{Runtime, fd::AsyncFd, submit};
    use futures_channel::oneshot;
    use interprocess::os::windows::named_pipe::{PipeListenerOptions, pipe_mode::Bytes};
    use interprocess::os::windows::security_descriptor::SecurityDescriptor;
    use widestring::U16CString;
    use windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;

    pub(crate) struct Pipe {
        reader: File,
        // The child can exit before its reader thread starts. Keep the instance connected
        // until the reader attaches, so its queued output and EOF can still be read.
        startup_writer: File,
    }

    fn private_pipe_path(stream: &str) -> io::Result<String> {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|error| io::Error::other(error.to_string()))?;
        Ok(format!(r"\\.\pipe\craft-process-{stream}-{:032x}", u128::from_le_bytes(nonce))) // format-tag-ok: temporary Windows pipe address
    }

    fn private_pipe_options(path: &str) -> io::Result<PipeListenerOptions<'_>> {
        let acl = U16CString::from_str("D:P(A;;GA;;;OW)(A;;GA;;;SY)").map_err(io::Error::other)?;
        let mut options = PipeListenerOptions::new().path(path);
        options.security_descriptor = Some(SecurityDescriptor::deserialize(acl.as_ucstr())?);
        options.accept_remote = false;
        Ok(options)
    }

    /// The parent is overlapped. The handle passed to the child is a normal blocking pipe.
    pub(crate) fn pair() -> io::Result<(Pipe, File)> {
        let path = private_pipe_path("output")?;
        let mut options = private_pipe_options(&path)?;
        // Match the receive capacity of the standard Windows child pipe. The listener's
        // default is smaller than each working chunk and throttles large captures.
        options.input_buffer_size_hint = 64 * 1024;
        // Interprocess opens its listener in overlapped mode. Preserve the owned handle.
        let reader = File::from(OwnedHandle::from(options.create_recv_only::<Bytes>()?));
        let writer = OpenOptions::new().write(true).security_qos_flags(SECURITY_IDENTIFICATION).open(path)?;
        let startup_writer = writer.try_clone()?;
        Ok((Pipe { reader, startup_writer }, writer))
    }

    /// Keeps the parent's end overlapped, as required by the standard library's `ChildStdin`.
    pub(crate) fn stdin_pair() -> io::Result<(std::process::ChildStdin, File)> {
        let path = private_pipe_path("input")?;
        let mut options = private_pipe_options(&path)?;
        options.output_buffer_size_hint = 64 * 1024;
        let writer = OwnedHandle::from(options.create_send_only::<Bytes>()?);
        let reader = OpenOptions::new().read(true).security_qos_flags(SECURITY_IDENTIFICATION).open(path)?;
        Ok((std::process::ChildStdin::from(writer), reader))
    }

    /// Dropping the sender ends the pending read on the worker's own completion port.
    pub(crate) type Stop = oneshot::Sender<()>;

    pub(crate) fn prepare(pipe: Pipe) -> io::Result<(Prepared, Stop)> {
        let (stop, stopped) = oneshot::channel();
        Ok((Prepared { pipe, stopped }, stop))
    }

    pub(crate) struct Prepared {
        pipe: Pipe,
        stopped: oneshot::Receiver<()>,
    }

    impl Prepared {
        pub(crate) fn open(self) -> io::Result<Reader> {
            let Pipe { reader, startup_writer } = self.pipe;
            let runtime = Runtime::new()?;
            let pipe = runtime.block_on(async {
                let pipe = AsyncFd::new(reader)?;
                submit(ConnectNamedPipe::new(pipe.to_shared_fd())).await.0?;
                Ok::<_, io::Error>(pipe)
            })?;
            drop(startup_writer);
            Ok(Reader { pipe, runtime, stopped: self.stopped })
        }
    }

    pub(crate) struct Reader {
        pipe: AsyncFd<File>,
        runtime: Runtime,
        stopped: oneshot::Receiver<()>,
    }

    impl super::ReadOutput for Reader {
        fn read_output(&mut self, buffer: &mut Vec<u8>) -> io::Result<usize> {
            if buffer.capacity() == 0 {
                return Ok(0);
            }
            let mut owned = std::mem::take(buffer);
            owned.clear();
            let result = self.runtime.block_on(read_until_stopped(&mut self.pipe, &mut self.stopped, owned));
            let Some(BufResult(result, owned)) = result else { return Err(super::stopped()) };
            *buffer = owned;
            result
        }
    }

    async fn read_until_stopped(pipe: &mut AsyncFd<File>, stopped: &mut oneshot::Receiver<()>, buffer: Vec<u8>) -> Option<BufResult<usize, Vec<u8>>> {
        until_stopped(stopped, pipe.read(buffer)).await
    }

    pub(crate) async fn until_stopped<T>(stopped: &mut oneshot::Receiver<()>, operation: impl Future<Output = T>) -> Option<T> {
        let mut operation = pin!(operation);
        poll_fn(|cx| {
            if Pin::new(&mut *stopped).poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            operation.as_mut().poll(cx).map(Some)
        })
        .await
    }

    #[cfg(test)]
    mod tests {
        use std::sync::{Arc, mpsc};
        use std::task::{Context, Wake, Waker};

        use super::*;

        struct Notify(mpsc::Sender<()>);

        impl Wake for Notify {
            fn wake(self: Arc<Self>) {
                let _ = self.0.send(());
            }
        }

        #[test]
        fn a_pending_windows_read_wakes_when_capture_stops() {
            let (pipe, writer) = pair().unwrap();
            let (prepared, stop) = prepare(pipe).unwrap();
            let mut reader = prepared.open().unwrap();
            let (notification, signal) = mpsc::channel();
            let waker = Waker::from(Arc::new(Notify(notification)));

            reader.runtime.block_on(async {
                let mut read = pin!(read_until_stopped(&mut reader.pipe, &mut reader.stopped, Vec::with_capacity(8)));
                let mut context = Context::from_waker(&waker);
                assert!(read.as_mut().poll(&mut context).is_pending());
                assert_eq!(signal.try_recv(), Err(mpsc::TryRecvError::Empty));

                drop(stop);
                assert_eq!(signal.try_recv(), Ok(()));
                assert!(matches!(read.as_mut().poll(&mut context), Poll::Ready(None)));
            });

            // The writer remains open until the cancelled reader has been destroyed.
            drop(reader);
            drop(writer);
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use std::io::{self, Read};

    pub(crate) type Pipe = Box<dyn Read + Send>;
    pub(crate) type Stop = ();

    pub(crate) struct Prepared(Pipe);

    pub(crate) fn prepare(pipe: Pipe) -> io::Result<(Prepared, Stop)> {
        Ok((Prepared(pipe), ()))
    }

    impl Prepared {
        pub(crate) fn open(self) -> io::Result<impl super::ReadOutput> {
            Ok(self.0)
        }
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use std::io::{self, Write};

    use super::{Pipe, ReadOutput, prepare};

    #[cfg(unix)]
    fn local_output() -> io::Result<(Pipe, std::os::unix::net::UnixStream)> {
        use std::fs::File;
        use std::os::fd::OwnedFd;
        use std::os::unix::net::UnixStream;

        let (reader, writer) = UnixStream::pair()?;
        Ok((File::from(OwnedFd::from(reader)), writer))
    }

    #[cfg(windows)]
    fn local_output() -> io::Result<(Pipe, impl Write)> {
        super::pair()
    }

    #[test]
    fn closing_the_writer_produces_eof_without_stopping_capture() {
        let (pipe, writer) = local_output().unwrap();
        let (prepared, stop) = prepare(pipe).unwrap();
        let mut reader = prepared.open().unwrap();

        drop(writer);
        assert_eq!(reader.read_output(&mut vec![0; 16]).unwrap(), 0);
        drop(stop);
    }

    #[test]
    fn stopping_an_output_reader_closes_it_while_the_writer_is_live() {
        let (pipe, mut writer) = local_output().unwrap();
        let (prepared, stop) = prepare(pipe).unwrap();
        let mut reader = prepared.open().unwrap();
        writer.write_all(b"first").unwrap();

        let mut buffer = vec![0; 16];
        let mut first = Vec::new();
        while first.len() < 5 {
            let n = reader.read_output(&mut buffer).unwrap();
            assert!(n > 0);
            first.extend_from_slice(&buffer[..n]);
        }
        assert_eq!(first, b"first");

        writer.write_all(b"second").unwrap();
        drop(stop);
        assert_eq!(reader.read_output(&mut buffer).unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
        drop(reader);
        #[cfg(unix)]
        {
            use rustix::event::{PollFd, PollFlags, poll};

            // A fork can briefly retain the output descriptor. Request the socket hangup
            // explicitly so Darwin registers a read watch for the peer closing.
            let mut output = [PollFd::new(&writer, PollFlags::HUP)];
            assert_eq!(poll(&mut output, None).unwrap(), 1);
            assert!(output[0].revents().contains(PollFlags::HUP));
        }
        assert_eq!(writer.write_all(b"late").unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    }
}
