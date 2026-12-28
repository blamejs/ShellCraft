use craft_vt::{Parser, Sink};

use crate::TerminalModel;

/// Receives successive output reads for one terminal model.
///
/// The feed owns the parser's state across reads. The caller keeps one feed per output stream
/// and supplies the model that belongs to that stream. The adapter performs no I/O or allocation.
#[derive(Debug, Default)]
pub struct TerminalFeed {
    parser: Parser,
}

impl TerminalFeed {
    /// Starts a feed with no partial character or escape sequence.
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies the actions decoded from a read, in order.
    ///
    /// Incomplete UTF-8 and escape sequences remain pending until the next read.
    pub fn advance(&mut self, model: &mut impl TerminalModel, bytes: &[u8]) {
        self.parser.advance(&mut ModelSink(model), bytes);
    }
}

struct ModelSink<'a, M>(&'a mut M);

impl<M: TerminalModel> Sink for ModelSink<'_, M> {
    fn print(&mut self, c: char) {
        self.0.print(c);
    }

    fn carriage_return(&mut self) {
        self.0.carriage_return();
    }

    fn line_feed(&mut self) {
        self.0.line_feed();
    }

    fn backspace(&mut self) {
        self.0.backspace();
    }

    fn tab(&mut self) {
        self.0.tab();
    }
}
