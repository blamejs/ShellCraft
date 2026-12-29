//! Native Windows pseudoconsole transport.
//!
//! A session starts with a fresh cursor. Give the input and output pipes to separate
//! host workers so both can make progress independently.

use std::io;
use std::os::windows::io::{AsHandle, OwnedHandle};
use std::time::Duration;

pub use conpty_oxide::ExitStatus;
pub use conpty_oxide::blocking::Command as CommandBuilder;
use conpty_oxide::blocking::{Child, OwnedReadHalf, OwnedWriteHalf};
use conpty_oxide::{ConPtyBackend, PtyController, SessionOptions, Size};

use crate::PtySize;

/// A Windows pseudoconsole and the job that runs its programs.
pub struct ConPty {
    child: Child,
    controller: PtyController,
}

/// A wait for the shell leader that owns neither the console nor its job.
pub struct LeaderWait(OwnedHandle);

impl LeaderWait {
    /// Waits for the shell leader on a dedicated worker. Dropping a managed `ConPty` stops its job.
    pub fn wait(self) -> io::Result<()> {
        if child_tree_windows::wait_exit(&self.0, Duration::MAX)? { Ok(()) } else { Err(io::Error::other("Waiting for the shell leader timed out")) }
    }
}

/// Independent handles for a host's input and output workers.
pub struct Pipes {
    /// Data read from the pseudoconsole. A read waits until output appears or the pipe closes.
    pub output: OwnedReadHalf,
    /// Data sent to the pseudoconsole. A write can wait for the console to read it.
    /// Keep this handle open until the child exits to collect its ordinary exit status.
    pub input: OwnedWriteHalf,
}

impl ConPty {
    /// Starts a child in a Windows pseudoconsole. Call this on a host worker.
    ///
    /// The host handles cursor queries it receives from the child. A new console starts at its
    /// own cursor position, independent of the console that launched the host.
    pub fn spawn(mut command: CommandBuilder, size: PtySize) -> io::Result<(Self, Pipes)> {
        let size = console_size(size)?;
        let backend = ConPtyBackend::system().map_err(|error| io::Error::new(io::ErrorKind::Unsupported, error))?;
        let options = SessionOptions::new().size(size).backend(backend);
        let session = command.spawn_with(options).map_err(|error| {
            let source = error.io_error();
            // Preserve the system's reason without the executable path in the backend's text.
            if let Some(code) = source.and_then(io::Error::raw_os_error) {
                io::Error::from_raw_os_error(code)
            } else {
                let kind = source.map_or(io::ErrorKind::Other, io::Error::kind);
                io::Error::new(kind, "could not start the program in the Windows pseudoconsole")
            }
        })?;
        let parts = session.into_parts();
        Ok((Self { child: parts.child, controller: parts.controller }, Pipes { output: parts.output, input: parts.input }))
    }

    /// Changes the terminal size in cells. Call this on the host worker while output is drained.
    pub fn resize(&self, size: PtySize) -> io::Result<()> {
        self.controller.resize(console_size(size)?).map_err(io::Error::other)
    }

    /// The current terminal dimensions in cells. Pixel dimensions are unavailable.
    pub fn size(&self) -> PtySize {
        let size = self.controller.size();
        PtySize::cells(size.rows(), size.cols())
    }

    /// Duplicates the already-owned shell handle so a worker can wait independently of the pipes.
    pub fn leader_wait(&self) -> io::Result<LeaderWait> {
        self.child.as_handle().try_clone_to_owned().map(LeaderWait)
    }

    /// Checks for the attached child's exit without waiting.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait().map_err(io::Error::other)
    }

    /// Collects the attached child's exit status on a waiting worker.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait().map_err(io::Error::other)
    }

    /// Stops the processes in this pseudoconsole's job, returning any termination error.
    pub fn kill(&mut self) -> io::Result<()> {
        self.child.kill().map_err(io::Error::other)
    }
}

/// Whether Windows provides the pseudoconsole operations the backend uses.
pub fn available() -> bool {
    ConPtyBackend::system().is_ok()
}

fn console_size(size: PtySize) -> io::Result<Size> {
    Size::try_new(size.cols, size.rows).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}
