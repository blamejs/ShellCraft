//! The input and screen boundary of one terminal session in the same process.

pub use shellcraft_model::{SessionEnd, SessionId, SessionPhase};

/// The size in cells of the terminal's visible screen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScreenSize {
    pub columns: u16,
    pub rows: u16,
}

/// Zero-based coordinates in the visible screen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScreenPosition {
    pub row: usize,
    pub column: usize,
}

/// The visible content of a terminal cell.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScreenCell {
    Blank,
    Single(char),
    Wide(char),
    Continuation,
}

/// Why a complete input event could not be queued.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputRejected {
    /// The event exceeds the space currently available. The caller can retry.
    Full,
    /// The event must be split before it can fit in the input queue.
    TooLarge { limit: usize },
    /// The terminal no longer accepts input.
    Closed,
}

/// The I/O progress made by one session poll.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SessionProgress {
    pub bytes_read: usize,
    pub bytes_written: usize,
    /// The canonical-mode line reached the PTY's line limit.
    pub input_line_overflow: bool,
    /// The terminal output stream closed and has no bytes left to read.
    pub output_closed: bool,
}

/// A terminal client can supply input and read the visible screen through this interface.
pub trait TerminalSession {
    type Error;

    fn id(&self) -> SessionId;
    fn phase(&self) -> SessionPhase;
    fn size(&self) -> ScreenSize;
    fn cursor(&self) -> ScreenPosition;
    fn cell(&self, row: usize, column: usize) -> Option<ScreenCell>;
    fn row_wrapped(&self, row: usize) -> Option<bool>;

    /// The number of rows retained in scrollback, indexed oldest first.
    fn history_len(&self) -> usize {
        0
    }

    fn history_cell(&self, _row: usize, _column: usize) -> Option<ScreenCell> {
        None
    }

    fn history_row_wrapped(&self, _row: usize) -> Option<bool> {
        None
    }

    /// The visible row indices changed since the previous acknowledgement.
    fn changed_rows(&self) -> impl Iterator<Item = usize> + '_;

    /// Acknowledges damage after the current rows have been consumed.
    fn clear_row_damage(&mut self);

    /// Queues all bytes in one input event or rejects the entire event.
    fn queue_input(&mut self, bytes: &[u8]) -> Result<(), InputRejected>;

    /// Runs one nonblocking I/O turn. A process exit is visible through [`Self::phase`].
    ///
    /// A client can keep polling after the child exits to read any remaining terminal output.
    fn poll(&mut self) -> Result<SessionProgress, Self::Error>;
}
