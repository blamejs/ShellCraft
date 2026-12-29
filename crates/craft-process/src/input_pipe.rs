//! Input writes owned by the process supervisor.

use std::io;
use std::process::ChildStdin;
use std::thread;

use crate::output_pipe::Stop;

pub(crate) fn spawn(input: ChildStdin, bytes: Vec<u8>) -> io::Result<Stop> {
    let (writer, stop) = imp::prepare(input)?;
    thread::Builder::new().name("craft-process-stdin".to_owned()).spawn(move || {
        let _ = writer.write(bytes);
    })?;
    Ok(stop)
}

#[cfg(unix)]
mod imp {
    use std::fs::File;
    use std::io::{self, Write};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::ChildStdin;

    use rustix::event::{PollFd, PollFlags, poll};
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
    use rustix::io::Errno;

    use crate::output_pipe::{Stop, stop_signal};

    pub(super) struct Writer {
        pipe: File,
        wake: UnixStream,
    }

    pub(super) fn prepare(input: ChildStdin) -> io::Result<(Writer, Stop)> {
        let pipe = File::from(OwnedFd::from(input));
        fcntl_setfl(&pipe, fcntl_getfl(&pipe)? | OFlags::NONBLOCK)?;
        let (wake, stop) = stop_signal()?;
        Ok((Writer { pipe, wake }, stop))
    }

    impl Writer {
        pub(super) fn write(mut self, bytes: Vec<u8>) -> io::Result<()> {
            let mut remaining = bytes.as_slice();
            while !remaining.is_empty() {
                let mut fds = [PollFd::new(&self.pipe, PollFlags::OUT), PollFd::new(&self.wake, PollFlags::IN)];
                match poll(&mut fds, None) {
                    Err(Errno::INTR) => continue,
                    Err(error) => return Err(error.into()),
                    Ok(_) => {}
                }
                if !fds[1].revents().is_empty() {
                    return Ok(());
                }
                match self.pipe.write(remaining) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(written) => remaining = remaining.get(written..).unwrap_or_default(),
                    Err(error) if matches!(error.kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) => continue,
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::fs::File;
    use std::io;
    use std::os::windows::io::OwnedHandle;
    use std::process::ChildStdin;

    use compio::BufResult;
    use compio::io::AsyncWriteExt;
    use compio::runtime::{Runtime, fd::AsyncFd};
    use futures_channel::oneshot;

    use crate::output_pipe::{Stop, until_stopped};

    pub(super) struct Writer {
        pipe: File,
        stopped: oneshot::Receiver<()>,
    }

    pub(super) fn prepare(input: ChildStdin) -> io::Result<(Writer, Stop)> {
        let (stop, stopped) = oneshot::channel();
        Ok((Writer { pipe: File::from(OwnedHandle::from(input)), stopped }, stop))
    }

    impl Writer {
        pub(super) fn write(mut self, bytes: Vec<u8>) -> io::Result<()> {
            let runtime = Runtime::new()?;
            runtime.block_on(async {
                let mut pipe = AsyncFd::new(self.pipe)?;
                if let Some(BufResult(result, _)) = until_stopped(&mut self.stopped, pipe.write_all(bytes)).await {
                    result?;
                }
                Ok(())
            })
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use std::io::{self, Write};
    use std::process::ChildStdin;

    pub(super) struct Writer(ChildStdin);

    pub(super) fn prepare(input: ChildStdin) -> io::Result<(Writer, ())> {
        Ok((Writer(input), ()))
    }

    impl Writer {
        pub(super) fn write(mut self, bytes: Vec<u8>) -> io::Result<()> {
            self.0.write_all(&bytes)
        }
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use std::io::{self, Read};
    use std::process::ChildStdin;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    #[cfg(unix)]
    fn pair() -> io::Result<(ChildStdin, impl Read)> {
        use std::os::fd::OwnedFd;
        let (reader, writer) = io::pipe()?;
        Ok((ChildStdin::from(OwnedFd::from(writer)), reader))
    }

    #[cfg(windows)]
    fn pair() -> io::Result<(ChildStdin, impl Read)> {
        crate::output_pipe::stdin_pair()
    }

    #[test]
    fn stopping_owned_input_closes_the_writer_without_delivering_the_remaining_bytes() {
        const BYTES: usize = 2 * 1024 * 1024;
        let (writer, mut reader) = pair().unwrap();
        let stop = super::spawn(writer, vec![b'x'; BYTES]).unwrap();
        drop(stop);
        let (send, receive) = mpsc::channel();
        let draining = thread::spawn(move || {
            let copied = io::copy(&mut reader, &mut io::sink());
            let _ = send.send(copied);
        });
        let copied = receive.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        draining.join().unwrap();
        assert!(copied < BYTES as u64, "stop still delivered the entire input");
    }
}
