//! The master side of a Unix PTY, set to non-blocking.

use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};

use rustix::fs::OFlags;
use rustix::io::{Errno, FdFlags};
use rustix::process::Pid;
use rustix::termios::{InputModes, LocalModes, SpecialCodeIndex, Termios, Winsize};

/// The size of a terminal in cells, and in pixels where the caller knows it (0 otherwise).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PtySize {
    /// Rows of cells.
    pub rows: u16,
    /// Columns of cells.
    pub cols: u16,
    /// Width in pixels, or 0.
    pub pixel_width: u16,
    /// Height in pixels, or 0.
    pub pixel_height: u16,
}

impl PtySize {
    /// A size of `rows` by `cols` cells with no pixel size.
    pub const fn cells(rows: u16, cols: u16) -> Self {
        Self { rows, cols, pixel_width: 0, pixel_height: 0 }
    }
}

impl Default for PtySize {
    /// 24 rows of 80 columns.
    fn default() -> Self {
        Self::cells(24, 80)
    }
}

/// The input modes of the terminal, read from its attributes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TermMode {
    /// The driver echoes input (`ECHO`).
    pub echo: bool,
    /// The driver collects input into lines (`ICANON`). Programs that read single keys, such as
    /// editors, turn it off.
    pub canonical: bool,
}

/// Identifies the process group currently reading a terminal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ForegroundGroup(Pid);

impl TermMode {
    /// Echo off with canonical mode on: the state a password prompt sets.
    pub fn hides_input(&self) -> bool {
        !self.echo && self.canonical
    }

    /// Whether a terminal reply can be read directly without being echoed as user input.
    pub fn accepts_replies(&self) -> bool {
        !self.echo && !self.canonical
    }
}

/// The result of one read from the master.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadResult {
    /// This many bytes were read.
    Data(usize),
    /// No output is waiting; read again once the master is readable.
    WouldBlock,
    /// Every process closed the terminal side, so no more output comes.
    Closed,
}

/// The result of one write to the master.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteResult {
    /// This many bytes were written, possibly fewer than given.
    Wrote(usize),
    /// The terminal's input buffer is full; write again once the master is writable.
    WouldBlock,
    /// The terminal side is closed.
    Closed,
}

/// The master side of a PTY. Reads and writes never block.
///
/// A `Pty` comes from [`Spawn::spawn`](crate::Spawn::spawn), or from [`Pty::adopt`] for a master
/// descriptor received from another process, for example over `SCM_RIGHTS`.
#[derive(Debug)]
pub struct Pty {
    fd: OwnedFd,
}

impl Pty {
    /// Takes over a PTY master descriptor. It sets the descriptor to non-blocking and
    /// close-on-exec, and fails with [`io::ErrorKind::InvalidInput`] when `fd` is not a PTY
    /// master.
    pub fn adopt(fd: OwnedFd) -> io::Result<Self> {
        if rustix::pty::ptsname(&fd, Vec::new()).is_err() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the descriptor is not a PTY master"));
        }
        Self::from_master(fd)
    }

    pub(crate) fn from_master(fd: OwnedFd) -> io::Result<Self> {
        let flags = rustix::fs::fcntl_getfl(&fd)?;
        rustix::fs::fcntl_setfl(&fd, flags | OFlags::NONBLOCK)?;
        let fd_flags = rustix::io::fcntl_getfd(&fd)?;
        rustix::io::fcntl_setfd(&fd, fd_flags | FdFlags::CLOEXEC)?;
        Ok(Self { fd })
    }

    /// Reads the output waiting on the master into `buf`. It makes one system call, retried
    /// only when a signal interrupts it. An empty `buf` fails with
    /// [`io::ErrorKind::InvalidInput`], because a read of 0 bytes could not be told apart from a
    /// closed terminal.
    pub fn read(&self, buf: &mut [u8]) -> io::Result<ReadResult> {
        if buf.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the read buffer is empty"));
        }
        loop {
            return match rustix::io::read(&self.fd, &mut *buf) {
                Ok(0) => Ok(ReadResult::Closed),
                Ok(n) => Ok(ReadResult::Data(n)),
                Err(Errno::INTR) => continue,
                Err(e) if is_would_block(e) => Ok(ReadResult::WouldBlock),
                // Linux reports EIO once the last descriptor of the terminal side is closed.
                Err(Errno::IO) => Ok(ReadResult::Closed),
                Err(e) => Err(e.into()),
            };
        }
    }

    /// Writes as much of `bytes` as the terminal's input buffer takes. It makes one system call,
    /// retried only when a signal interrupts it.
    pub fn write(&self, bytes: &[u8]) -> io::Result<WriteResult> {
        loop {
            return match rustix::io::write(&self.fd, bytes) {
                Ok(n) => Ok(WriteResult::Wrote(n)),
                Err(Errno::INTR) => continue,
                Err(e) if is_would_block(e) => Ok(WriteResult::WouldBlock),
                Err(Errno::IO) => Ok(WriteResult::Closed),
                Err(e) => Err(e.into()),
            };
        }
    }

    /// Sets the terminal size. The kernel sends `SIGWINCH` to the terminal's foreground process
    /// group.
    pub fn resize(&self, size: PtySize) -> io::Result<()> {
        let ws = Winsize { ws_row: size.rows, ws_col: size.cols, ws_xpixel: size.pixel_width, ws_ypixel: size.pixel_height };
        rustix::termios::tcsetwinsize(&self.fd, ws)?;
        Ok(())
    }

    /// The terminal size.
    pub fn size(&self) -> io::Result<PtySize> {
        let ws = rustix::termios::tcgetwinsize(&self.fd)?;
        Ok(PtySize { rows: ws.ws_row, cols: ws.ws_col, pixel_width: ws.ws_xpixel, pixel_height: ws.ws_ypixel })
    }

    /// The echo and canonical modes, from the terminal attributes (one `tcgetattr` call).
    pub fn mode(&self) -> io::Result<TermMode> {
        Ok(self.attrs()?.0)
    }

    /// Reads the current foreground process group from the PTY.
    pub fn foreground_group(&self) -> io::Result<ForegroundGroup> {
        rustix::termios::tcgetpgrp(&self.fd).map(ForegroundGroup).map_err(Into::into)
    }

    /// The modes and the line-editing characters, from one `tcgetattr` call.
    pub(crate) fn attrs(&self) -> io::Result<(TermMode, LineControls)> {
        let t = rustix::termios::tcgetattr(&self.fd)?;
        let mode = TermMode { echo: t.local_modes.contains(LocalModes::ECHO), canonical: t.local_modes.contains(LocalModes::ICANON) };
        Ok((mode, LineControls::from_termios(&t)))
    }

    /// Gives back the master descriptor, for example to send it to another process.
    pub fn into_master(self) -> OwnedFd {
        self.fd
    }

    /// A duplicate of the master descriptor, close-on-exec, sharing the same open terminal.
    pub fn try_clone_master(&self) -> io::Result<OwnedFd> {
        self.fd.try_clone()
    }
}

/// The value of a control character that is switched off (`_POSIX_VDISABLE`).
#[cfg(any(target_os = "linux", target_os = "android"))]
const VDISABLE: u8 = 0;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
const VDISABLE: u8 = 0xff;

/// What a byte written in canonical mode does to the line in progress, accounting for input modes and control characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineEffect {
    /// The byte joins the line.
    Byte,
    /// The driver drops CR with `IGNCR`, consumes flow control with `IXON`, or consumes a signal with `ISIG` and `NOFLSH` on.
    Ignored,
    /// The mapped byte ends the line: NL, `VEOL`, `VEOL2` or `VEOF`.
    End,
    /// The byte throws the line away: `VKILL`, or `VINTR`, `VQUIT` or `VSUSP` with `ISIG` on and `NOFLSH` off.
    Clear,
    /// The byte removes the last byte of the line: `VERASE`.
    Erase,
}

/// The input mapping and characters that end, clear or shorten the line in canonical mode.
/// `ISTRIP` strips each received byte to seven bits, then flow-control and signal characters are
/// compared, then CR and NL are mapped, then end, kill and erase characters are compared.
/// `IGNCR` drops received CR, otherwise `ICRNL` maps it to NL; `INLCR` maps received NL to CR
/// without applying `ICRNL` again. Unmapped CR counts as a byte unless the terminal sets it as one
/// of the characters below. With `ISIG` on, signal characters clear the line with `NOFLSH` off
/// and leave the count unchanged with `NOFLSH` on. `VKILL` clears the line in both cases.
/// `VEOL2` ends the line only with `IEXTEN` on. With `IXON` on, `VSTART` and `VSTOP` are ignored.
/// `VWERASE`, `VLNEXT`, `VREPRINT` and `IUTF8` multibyte erase are counted byte by byte, so the count
/// can exceed the driver's and `line_overflow` can be reported for a line the driver still holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LineControls {
    /// One bit per byte value that is not a plain byte of the line.
    special: [u64; 4],
    input_modes: InputModes,
    ends: [Option<u8>; 3],
    kill: Option<u8>,
    signals: [Option<u8>; 3],
    flow: [Option<u8>; 2],
    extended: [Option<u8>; 4],
    #[cfg(any(target_os = "linux", target_os = "android"))]
    lowercase: bool,
    noflsh: bool,
    erase: Option<u8>,
}

impl LineControls {
    fn from_termios(t: &Termios) -> Self {
        let cc = |i: SpecialCodeIndex| Some(t.special_codes[i]).filter(|&v| v != VDISABLE);
        let isig = t.local_modes.contains(LocalModes::ISIG);
        let signal = |i: SpecialCodeIndex| if isig { cc(i) } else { None };
        let ixon = t.input_modes.contains(InputModes::IXON);
        let flow = |i: SpecialCodeIndex| if ixon { cc(i) } else { None };
        #[cfg(any(target_vendor = "apple", target_os = "freebsd", target_os = "dragonfly", target_os = "openbsd", target_os = "netbsd"))]
        let extended = if t.local_modes.contains(LocalModes::IEXTEN) {
            [cc(SpecialCodeIndex::VLNEXT), cc(SpecialCodeIndex::VDISCARD), signal(SpecialCodeIndex::VDSUSP), cc(SpecialCodeIndex::VSTATUS)]
        } else {
            [None; 4]
        };
        #[cfg(not(any(target_vendor = "apple", target_os = "freebsd", target_os = "dragonfly", target_os = "openbsd", target_os = "netbsd")))]
        let extended = [None; 4];
        let mut c = Self {
            special: [0; 4],
            input_modes: t.input_modes,
            ends: [
                cc(SpecialCodeIndex::VEOL),
                if t.local_modes.contains(LocalModes::IEXTEN) { cc(SpecialCodeIndex::VEOL2) } else { None },
                cc(SpecialCodeIndex::VEOF),
            ],
            kill: cc(SpecialCodeIndex::VKILL),
            signals: [signal(SpecialCodeIndex::VINTR), signal(SpecialCodeIndex::VQUIT), signal(SpecialCodeIndex::VSUSP)],
            flow: [flow(SpecialCodeIndex::VSTART), flow(SpecialCodeIndex::VSTOP)],
            extended,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            lowercase: t.local_modes.contains(LocalModes::IEXTEN) && t.input_modes.contains(InputModes::IUCLC),
            noflsh: t.local_modes.contains(LocalModes::NOFLSH),
            erase: cc(SpecialCodeIndex::VERASE),
        };
        for b in [c.erase, c.kill].into_iter().chain(c.ends).chain(c.signals).chain(c.flow).flatten() {
            if b != b'\r' && b != b'\n' {
                c.special[usize::from(b >> 6)] |= 1 << (b & 63);
            }
        }
        for b in *b"\r\n" {
            if c.mapped_effect(b) != LineEffect::Byte {
                c.special[usize::from(b >> 6)] |= 1 << (b & 63);
            }
        }
        if c.input_modes.contains(InputModes::ISTRIP) {
            c.special[2] |= c.special[0];
            c.special[3] |= c.special[1];
        }
        c
    }

    /// What `b` does to the line in progress. Most bytes take one bit test.
    pub(crate) fn effect(&self, b: u8) -> LineEffect {
        if self.special[usize::from(b >> 6)] & (1 << (b & 63)) == 0 {
            return LineEffect::Byte;
        }
        self.mapped_effect(b)
    }

    /// Whether these reply bytes pass the noncanonical line discipline unchanged.
    pub(crate) fn literal_reply(&self, reply: &[u8]) -> bool {
        if !reply.is_ascii() {
            return false;
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if self.lowercase && reply.iter().any(u8::is_ascii_uppercase) {
            return false;
        }
        reply.iter().all(|&byte| {
            !(self.signals.contains(&Some(byte))
                || self.flow.contains(&Some(byte))
                || self.extended.contains(&Some(byte))
                || (byte == b'\r' && self.input_modes.intersects(InputModes::IGNCR | InputModes::ICRNL))
                || (byte == b'\n' && self.input_modes.contains(InputModes::INLCR)))
        })
    }

    fn mapped_effect(&self, b: u8) -> LineEffect {
        let b = if self.input_modes.contains(InputModes::ISTRIP) { b & 0x7f } else { b };
        if self.flow.contains(&Some(b)) {
            return LineEffect::Ignored;
        }
        if self.signals.contains(&Some(b)) {
            return if self.noflsh { LineEffect::Ignored } else { LineEffect::Clear };
        }
        let b = match b {
            b'\r' if self.input_modes.contains(InputModes::IGNCR) => return LineEffect::Ignored,
            b'\r' if self.input_modes.contains(InputModes::ICRNL) => b'\n',
            b'\n' if self.input_modes.contains(InputModes::INLCR) => b'\r',
            _ => b,
        };
        let b = Some(b);
        if b == Some(b'\n') || self.ends.contains(&b) {
            LineEffect::End
        } else if self.kill == b {
            LineEffect::Clear
        } else if self.erase == b {
            LineEffect::Erase
        } else {
            LineEffect::Byte
        }
    }
}

fn is_would_block(e: Errno) -> bool {
    e == Errno::AGAIN || e == Errno::WOULDBLOCK
}

impl AsFd for Pty {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl AsRawFd for Pty {
    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}
