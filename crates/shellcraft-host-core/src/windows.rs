use std::convert::Infallible;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError as LaunchError};
use std::sync::{Arc, OnceLock};
use std::thread::{self, Thread};

use craft_pty::PtySize;
pub use craft_pty::windows::CommandBuilder as WindowsCommand;
use craft_pty::windows::{ConPty, LeaderWait};
use craft_queue::{Consumer, Pool, Producer, Ring, SlotPool, SlotRef, TryRecvError, TrySendError, Wake};
use craft_term_grid::{Cell, Grid, TerminalFeed, TerminalModel};
use shellcraft_model::{SessionEvent, SessionLifecycle};
use shellcraft_proto::session::{
    InputRejected, ScreenCell, ScreenPosition, ScreenSize, SessionEnd, SessionId, SessionPhase, SessionProgress, TerminalSession,
};

const BURST_BYTES: usize = 64 * 1024;
const INPUT_SLOTS: usize = 4;
const OUTPUT_SLOTS: usize = 16;

/// The result of launching a native Windows session on a dedicated startup worker.
pub struct PendingWindowsSession(Option<Receiver<io::Result<WindowsSession>>>);

impl PendingWindowsSession {
    /// Takes the launch result if it is ready and leaves the caller free to do other work.
    pub fn try_take(&mut self) -> io::Result<Option<WindowsSession>> {
        let Some(receiver) = &self.0 else { return Ok(None) };
        match receiver.try_recv() {
            Ok(result) => {
                self.0 = None;
                result.map(Some)
            }
            Err(LaunchError::Empty) => Ok(None),
            Err(LaunchError::Disconnected) => {
                self.0 = None;
                Err(io::Error::other("Terminal startup worker stopped"))
            }
        }
    }

    /// Waits for startup on a dedicated native host, where no UI or active I/O is blocked.
    pub fn wait(self) -> io::Result<WindowsSession> {
        self.0.ok_or_else(|| io::Error::other("Terminal launch result was already taken"))?.recv().map_err(io::Error::other)?
    }
}

/// A Windows pseudoconsole with bounded I/O, one owning worker and a retained screen.
pub struct WindowsSession {
    console: Option<ConPty>,
    shutdown: Sender<ConPty>,
    shutdown_done: Option<thread::JoinHandle<io::Result<()>>>,
    leader_exit: Receiver<io::Result<()>>,
    input: Option<Producer<SlotRef<Block>>>,
    input_slots: SlotPool<Block>,
    input_error: Receiver<io::Error>,
    output: Option<Consumer<Output>>,
    io_state: Arc<WorkerState>,
    wake_owner: Arc<dyn Wake>,
    lifecycle: SessionLifecycle,
    size: ScreenSize,
    grid: Grid,
    feed: TerminalFeed,
    output_closed: bool,
}

impl WindowsSession {
    /// Starts a program on ConPTY. `wake_owner` signals I/O progress and shell leader exit.
    pub fn launch(
        id: SessionId,
        size: ScreenSize,
        history: usize,
        command: WindowsCommand,
        wake_owner: Arc<dyn Wake>,
    ) -> io::Result<PendingWindowsSession> {
        if size.rows == 0 || size.columns == 0 || i16::try_from(size.rows).is_err() || i16::try_from(size.columns).is_err() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Terminal dimensions are out of range"));
        }
        let (result, pending) = mpsc::sync_channel(1);
        thread::Builder::new().name("shellcraft-conpty-start".into()).spawn(move || {
            let session = Self::begin(id, size, history, command, Arc::clone(&wake_owner));
            let _ = result.send(session);
            wake_owner.wake();
        })?;
        Ok(PendingWindowsSession(Some(pending)))
    }

    fn begin(id: SessionId, size: ScreenSize, history: usize, command: WindowsCommand, wake_owner: Arc<dyn Wake>) -> io::Result<Self> {
        let grid = Grid::new(usize::from(size.columns), usize::from(size.rows), history).map_err(io::Error::other)?;
        let read_wake = Arc::new(ThreadWake::default());
        let write_wake = Arc::new(ThreadWake::default());
        let input_slots = input_pool(&wake_owner)?;
        let output_slots = Pool::new(OUTPUT_SLOTS + 1).map_err(io::Error::other)?.wake(read_wake.clone()).build(Block::new);
        let (input, to_write) = Ring::new(INPUT_SLOTS)
            .map_err(io::Error::other)?
            .wake_consumer(write_wake.clone())
            .wake_producer(Arc::clone(&wake_owner))
            .single_producer();
        let (to_read, output) = Ring::new(OUTPUT_SLOTS)
            .map_err(io::Error::other)?
            .wake_producer(read_wake.clone())
            .wake_consumer(Arc::clone(&wake_owner))
            .single_producer();
        let io_state = Arc::new(WorkerState::default());
        let (console, pipes) = ConPty::spawn(command, PtySize::cells(size.rows, size.columns))?;
        let (shutdown, shutdown_done, leader_exit) = start_shutdown(console.leader_wait()?, Arc::clone(&wake_owner))?;
        if let Err(error) = thread::Builder::new().name("shellcraft-conpty-read".into()).spawn(move || {
            read_wake.bind();
            read_output(pipes.output, output_slots, to_read);
        }) {
            let _ = shutdown.send(console);
            return Err(error);
        }
        let written = Arc::clone(&io_state);
        let writer_owner = Arc::clone(&wake_owner);
        let (write_error, input_error) = mpsc::sync_channel(1);
        if let Err(error) = thread::Builder::new().name("shellcraft-conpty-write".into()).spawn(move || {
            write_wake.bind();
            write_input(pipes.input, to_write, &written, &write_error, writer_owner.as_ref());
        }) {
            let _ = shutdown.send(console);
            return Err(error);
        }
        let mut lifecycle = SessionLifecycle::new(id);
        let _ = lifecycle.apply(SessionEvent::HostStarted);
        Ok(Self {
            console: Some(console),
            shutdown,
            shutdown_done: Some(shutdown_done),
            leader_exit,
            input: Some(input),
            input_slots,
            input_error,
            output: Some(output),
            io_state,
            wake_owner,
            lifecycle,
            size,
            grid,
            feed: TerminalFeed::new(),
            output_closed: false,
        })
    }

    /// Stops the terminal and waits for teardown before a dedicated host process exits.
    pub fn close_and_wait(mut self) -> io::Result<()> {
        self.finish();
        if let Some(worker) = self.shutdown_done.take() {
            worker.join().map_err(|_| io::Error::other("Windows cleanup worker stopped"))??;
        }
        Ok(())
    }

    fn finish(&mut self) {
        drop(self.input.take());
        drop(self.output.take());
        if let Some(console) = self.console.take() {
            let _ = self.shutdown.send(console);
        }
    }
}

impl TerminalSession for WindowsSession {
    type Error = io::Error;

    fn id(&self) -> SessionId {
        self.lifecycle.id()
    }

    fn phase(&self) -> SessionPhase {
        self.lifecycle.phase()
    }

    fn size(&self) -> ScreenSize {
        self.size
    }

    fn cursor(&self) -> ScreenPosition {
        let cursor = self.grid.cursor();
        ScreenPosition { row: cursor.row, column: cursor.column }
    }

    fn cell(&self, row: usize, column: usize) -> Option<ScreenCell> {
        self.grid.cell(row, column).map(screen_cell)
    }

    fn row_wrapped(&self, row: usize) -> Option<bool> {
        self.grid.row_wrapped(row)
    }

    fn history_len(&self) -> usize {
        self.grid.history_len()
    }

    fn history_cell(&self, row: usize, column: usize) -> Option<ScreenCell> {
        self.grid.history_cell(row, column).map(screen_cell)
    }

    fn history_row_wrapped(&self, row: usize) -> Option<bool> {
        self.grid.history_row_wrapped(row)
    }

    fn changed_rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.grid.changed_rows()
    }

    fn clear_row_damage(&mut self) {
        self.grid.clear_row_damage();
    }

    fn queue_input(&mut self, bytes: &[u8]) -> Result<(), InputRejected> {
        let Some(input) = &self.input else { return Err(InputRejected::Closed) };
        if self.lifecycle.phase() != SessionPhase::Live || self.io_state.input_closed.load(Ordering::Acquire) {
            return Err(InputRejected::Closed);
        }
        if bytes.len() > BURST_BYTES {
            return Err(InputRejected::TooLarge { limit: BURST_BYTES });
        }
        let Ok(Some(block)) = self.input_slots.try_fill(|slot| {
            slot.bytes[..bytes.len()].copy_from_slice(bytes);
            slot.len = bytes.len();
            Ok::<_, Infallible>(())
        }) else {
            return Err(InputRejected::Full);
        };
        input.try_send(block).map_err(|error| match error {
            TrySendError::Full(_) | TrySendError::Contended(_) => InputRejected::Full,
            TrySendError::Closed(_) => InputRejected::Closed,
        })
    }

    fn poll(&mut self) -> io::Result<SessionProgress> {
        let Some(output) = &self.output else { return Ok(SessionProgress { output_closed: true, ..SessionProgress::default() }) };
        let (bytes_read, output_closed) = drain_output(output, &mut self.feed, &mut self.grid, self.wake_owner.as_ref())?;
        self.output_closed |= output_closed;
        if let Some(console) = &mut self.console
            && self.lifecycle.phase() == SessionPhase::Live
        {
            match self.leader_exit.try_recv() {
                Ok(result) => {
                    result?;
                    let status = console.try_wait()?.ok_or_else(|| io::Error::other("The shell leader exit status is unavailable"))?;
                    let _ = self.lifecycle.apply(SessionEvent::Ended(SessionEnd::ProcessExited { code: Some(status.code().cast_signed()) }));
                }
                Err(LaunchError::Empty) => {}
                Err(LaunchError::Disconnected) => return Err(io::Error::other("Terminal exit worker stopped")),
            }
        }
        Ok(SessionProgress {
            bytes_read,
            bytes_written: self.io_state.input_progress(&self.input_error, self.wake_owner.as_ref())?,
            output_closed: self.output_closed,
            input_line_overflow: false,
        })
    }
}

fn input_pool(wake_owner: &Arc<dyn Wake>) -> io::Result<SlotPool<Block>> {
    Ok(Pool::new(INPUT_SLOTS + 1).map_err(io::Error::other)?.wake(Arc::clone(wake_owner)).build(Block::new))
}

fn drain_output(output: &Consumer<Output>, feed: &mut TerminalFeed, grid: &mut Grid, wake_owner: &dyn Wake) -> io::Result<(usize, bool)> {
    let mut bytes_read = 0;
    for _ in 0..OUTPUT_SLOTS {
        match output.try_recv() {
            Ok(Output::Data(block)) => {
                feed.advance(grid, &block.bytes[..block.len]);
                bytes_read += block.len;
            }
            Ok(Output::End) => {
                feed.finish(grid);
                return Ok((bytes_read, true));
            }
            Ok(Output::Failed(error)) => return Err(error),
            Err(TryRecvError::Closed) => return Ok((bytes_read, true)),
            Err(TryRecvError::Empty | TryRecvError::Contended) => return Ok((bytes_read, false)),
        }
    }
    // A full budget never tried an empty receive, so the ring may not have armed a wake.
    wake_owner.wake();
    Ok((bytes_read, false))
}

impl Drop for WindowsSession {
    fn drop(&mut self) {
        self.finish();
    }
}

type Shutdown = (Sender<ConPty>, thread::JoinHandle<io::Result<()>>, Receiver<io::Result<()>>);

fn start_shutdown(leader: LeaderWait, wake_owner: Arc<dyn Wake>) -> io::Result<Shutdown> {
    let (exit, leader_exit) = mpsc::sync_channel(1);
    let observer = thread::Builder::new().name("shellcraft-conpty-exit".into()).spawn(move || {
        let _ = exit.send(leader.wait());
        wake_owner.wake();
    })?;
    let (send, receive) = mpsc::channel::<ConPty>();
    let worker = thread::Builder::new().name("shellcraft-conpty-stop".into()).spawn(move || {
        // Moving the console here drops its job even when explicit termination fails. The
        // observer owns only a process handle, so it can leave its wait once the job closes.
        let stopped = receive.recv().map_or(Ok(()), stop_console);
        stopped.and(observer.join().map_err(|_| io::Error::other("Terminal exit worker stopped")))
    })?;
    Ok((send, worker, leader_exit))
}

fn stop_console(mut console: ConPty) -> io::Result<()> {
    let exited = console.try_wait()?.is_some();
    console.kill()?;
    if !exited {
        console.wait()?;
    }
    Ok(())
}

#[derive(Default)]
struct ThreadWake(OnceLock<Thread>);

impl ThreadWake {
    fn bind(&self) {
        let _ = self.0.set(thread::current());
    }
}

impl Wake for ThreadWake {
    fn wake(&self) {
        if let Some(worker) = self.0.get() {
            worker.unpark();
        }
    }
}

#[derive(Default)]
struct WorkerState {
    input_closed: AtomicBool,
    written: AtomicUsize,
}

impl WorkerState {
    fn input_progress(&self, errors: &Receiver<io::Error>, wake_owner: &dyn Wake) -> io::Result<usize> {
        let closed = self.input_closed.load(Ordering::Acquire);
        let written = self.written.swap(0, Ordering::AcqRel);
        if closed {
            if written != 0 {
                // Let the owner see accepted bytes before it sees a terminal write error.
                wake_owner.wake();
            } else if let Ok(error) = errors.try_recv() {
                return Err(error);
            }
        }
        Ok(written)
    }
}

struct Block {
    bytes: Box<[u8]>,
    len: usize,
}

impl Block {
    fn new() -> Self {
        Self { bytes: vec![0; BURST_BYTES].into_boxed_slice(), len: 0 }
    }
}

enum Output {
    Data(SlotRef<Block>),
    End,
    Failed(io::Error),
}

fn read_output(mut source: impl Read, mut slots: SlotPool<Block>, output: Producer<Output>) {
    while !output.is_closed() {
        match slots.try_fill(|slot| {
            slot.len = source.read(&mut slot.bytes)?;
            Ok::<_, io::Error>(())
        }) {
            Ok(Some(block)) if block.len == 0 => {
                send_output(&output, Output::End);
                return;
            }
            Ok(Some(block)) => {
                if !send_output(&output, Output::Data(block)) {
                    return;
                }
            }
            Ok(None) => thread::park(),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {
                send_output(&output, Output::End);
                return;
            }
            Err(error) => {
                send_output(&output, Output::Failed(error));
                return;
            }
        }
    }
}

fn send_output(output: &Producer<Output>, mut event: Output) -> bool {
    loop {
        match output.try_send(event) {
            Ok(()) => return true,
            Err(TrySendError::Closed(_)) => return false,
            Err(TrySendError::Full(retained) | TrySendError::Contended(retained)) => {
                event = retained;
                thread::park();
            }
        }
    }
}

fn write_input(mut sink: impl Write, input: Consumer<SlotRef<Block>>, state: &WorkerState, errors: &SyncSender<io::Error>, wake_owner: &dyn Wake) {
    'worker: loop {
        match input.try_recv() {
            Ok(block) => {
                let mut sent = 0;
                while sent < block.len {
                    match sink.write(&block.bytes[sent..block.len]) {
                        Ok(0) => break 'worker,
                        Ok(count) => {
                            sent += count;
                            state.written.fetch_add(count, Ordering::Release);
                            wake_owner.wake();
                        }
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(error) => {
                            if !input_pipe_closed(&error) {
                                let _ = errors.try_send(error);
                            }
                            break 'worker;
                        }
                    }
                }
            }
            Err(TryRecvError::Empty | TryRecvError::Contended) => thread::park(),
            Err(TryRecvError::Closed) => break,
        }
    }
    state.input_closed.store(true, Ordering::Release);
    wake_owner.wake();
}

fn input_pipe_closed(error: &io::Error) -> bool {
    const ERROR_HANDLE_EOF: i32 = 38;
    const ERROR_PIPE_NOT_CONNECTED: i32 = 233;
    matches!(error.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof | io::ErrorKind::NotConnected)
        || matches!(error.raw_os_error(), Some(ERROR_HANDLE_EOF | ERROR_PIPE_NOT_CONNECTED))
}

fn screen_cell(cell: Cell) -> ScreenCell {
    match cell {
        Cell::Blank => ScreenCell::Blank,
        Cell::Single(c) => ScreenCell::Single(c),
        Cell::Wide(c) => ScreenCell::Wide(c),
        Cell::Continuation => ScreenCell::Continuation,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct CountWake(AtomicUsize);

    impl Wake for CountWake {
        fn wake(&self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    struct PartialWrite(Option<io::Error>);

    impl Write for PartialWrite {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() == 4 { Ok(2) } else { Err(self.0.take().unwrap()) }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn input_progress_keeps_written_bytes_and_reports_unexpected_errors_once() -> Result<(), Box<dyn std::error::Error>> {
        for (error, expected) in
            [(io::Error::from_raw_os_error(233), None), (io::Error::from(io::ErrorKind::PermissionDenied), Some(io::ErrorKind::PermissionDenied))]
        {
            let wake = CountWake::default();
            let state = WorkerState::default();
            let (send, receive) = Ring::new(INPUT_SLOTS)?.single_producer();
            let mut pool = Pool::new(1)?.build(Block::new);
            let slot = pool
                .try_fill(|slot| {
                    slot.bytes[..4].copy_from_slice(b"test");
                    slot.len = 4;
                    Ok::<_, Infallible>(())
                })?
                .unwrap();
            assert!(send.try_send(slot).is_ok());
            let (error_send, errors) = mpsc::sync_channel(1);
            write_input(PartialWrite(Some(error)), receive, &state, &error_send, &wake);
            assert!(state.input_closed.load(Ordering::Acquire));
            assert_eq!(state.input_progress(&errors, &wake)?, 2);
            assert_eq!(state.input_progress(&errors, &wake).err().map(|error| error.kind()), expected);
            assert_eq!(state.input_progress(&errors, &wake)?, 0);
        }
        Ok(())
    }

    #[test]
    fn a_full_output_turn_requests_a_poll_before_the_reader_publishes_again() -> Result<(), Box<dyn std::error::Error>> {
        let wake = Arc::new(CountWake::default());
        let (producer, consumer) = Ring::new(OUTPUT_SLOTS)?.wake_consumer(wake.clone()).single_producer();
        let mut pool = Pool::new(OUTPUT_SLOTS + 1)?.build(Block::new);
        for byte in std::iter::repeat_n(b'x', OUTPUT_SLOTS) {
            let slot = pool
                .try_fill(|slot| {
                    slot.bytes[0] = byte;
                    slot.len = 1;
                    Ok::<_, Infallible>(())
                })?
                .unwrap();
            assert!(producer.try_send(Output::Data(slot)).is_ok());
        }
        let mut grid = Grid::new(40, 3, 0)?;
        let mut feed = TerminalFeed::new();
        assert_eq!(drain_output(&consumer, &mut feed, &mut grid, wake.as_ref())?, (OUTPUT_SLOTS, false));
        assert_eq!(wake.0.load(Ordering::Relaxed), 1);
        let late = pool
            .try_fill(|slot| {
                slot.bytes[0] = b'y';
                slot.len = 1;
                Ok::<_, Infallible>(())
            })?
            .unwrap();
        assert!(producer.try_send(Output::Data(late)).is_ok());
        assert_eq!(drain_output(&consumer, &mut feed, &mut grid, wake.as_ref())?, (1, false));
        assert_eq!(grid.cell(0, OUTPUT_SLOTS), Some(Cell::Single('y')));
        Ok(())
    }

    #[test]
    fn reader_eof_finishes_utf8_but_a_queue_closed_after_a_read_error_does_not() -> Result<(), Box<dyn std::error::Error>> {
        struct Tail {
            bytes: &'static [u8],
            end: Option<io::ErrorKind>,
        }

        impl Read for Tail {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                if self.bytes.is_empty() {
                    return self.end.map_or(Ok(0), |error| Err(error.into()));
                }
                self.bytes.read(out)
            }
        }

        let wake = CountWake::default();
        for end in [None, Some(io::ErrorKind::BrokenPipe), Some(io::ErrorKind::PermissionDenied)] {
            let (producer, consumer) = Ring::new(OUTPUT_SLOTS)?.single_producer();
            let pool = Pool::new(OUTPUT_SLOTS + 1)?.build(Block::new);
            let mut grid = Grid::new(12, 3, 0)?;
            let mut feed = TerminalFeed::new();

            read_output(Tail { bytes: b"A\xe2\x98", end }, pool, producer);
            let first = drain_output(&consumer, &mut feed, &mut grid, &wake);
            let failed = end == Some(io::ErrorKind::PermissionDenied);
            if failed {
                assert_eq!(first.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            } else {
                assert_eq!(first?, (3, true));
            }
            assert_eq!(drain_output(&consumer, &mut feed, &mut grid, &wake)?, (0, true));
            assert_eq!(grid.cell(0, 0), Some(Cell::Single('A')));
            assert_eq!(grid.cell(0, 1), Some(if failed { Cell::Blank } else { Cell::Single('\u{fffd}') }));
            assert_eq!(grid.cell(0, 2), Some(Cell::Blank));
        }
        Ok(())
    }

    #[test]
    fn input_retries_are_woken_after_a_delayed_slot_release() -> Result<(), Box<dyn std::error::Error>> {
        let wake = Arc::new(CountWake::default());
        let signal: Arc<dyn Wake> = wake.clone();
        let mut pool = input_pool(&signal)?;
        let mut slots = Vec::new();
        for _ in 0..=INPUT_SLOTS {
            slots.push(pool.try_fill(|_| Ok::<_, Infallible>(()))?.unwrap());
        }
        let released = slots.pop().unwrap();
        let (allow_release, before_release) = mpsc::channel();
        let worker = thread::spawn(move || {
            assert!(before_release.recv().is_ok());
            drop(released);
        });
        assert!(pool.try_fill(|_| Ok::<_, Infallible>(()))?.is_none());
        assert_eq!(wake.0.load(Ordering::Relaxed), 0);
        allow_release.send(())?;
        assert!(worker.join().is_ok());
        assert_eq!(wake.0.load(Ordering::Relaxed), 1);
        assert!(pool.try_fill(|_| Ok::<_, Infallible>(()))?.is_some());
        Ok(())
    }
}
