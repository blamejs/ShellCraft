use craft_vt::{Parser, ScreenControl, SgrParams, Sink};

use crate::TerminalModel;

pub use craft_vt::{OscTerminator, Query as TerminalQuery};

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
        self.advance_with_queries(model, bytes, |_, _| {});
    }

    /// Ends the output stream, displaying a replacement for any partial printable UTF-8 character.
    pub fn finish<M: TerminalModel>(&mut self, model: &mut M) {
        self.parser.finish(&mut ModelSink { model, query: |_: &M, _| {} });
    }

    /// Applies display actions and reports queries with the model at that point in the stream.
    ///
    /// The caller handles any replies. A query does not change the display.
    pub fn advance_with_queries<M: TerminalModel>(&mut self, model: &mut M, bytes: &[u8], query: impl FnMut(&M, TerminalQuery)) {
        self.parser.advance(&mut ModelSink { model, query }, bytes);
    }
}

struct ModelSink<'a, M, Q> {
    model: &'a mut M,
    query: Q,
}

impl<M: TerminalModel, Q: FnMut(&M, TerminalQuery)> Sink for ModelSink<'_, M, Q> {
    fn print(&mut self, c: char) {
        self.model.print(c);
    }

    fn repeat_graphic(&mut self, count: u16) {
        self.model.repeat_graphic(count);
    }

    fn carriage_return(&mut self) {
        self.model.carriage_return();
    }

    fn line_feed(&mut self) {
        self.model.line_feed();
    }

    fn backspace(&mut self) {
        self.model.backspace();
    }

    fn tab(&mut self) {
        self.model.tab();
    }

    fn graphic_rendition(&mut self, params: SgrParams<'_>) {
        self.model.graphic_rendition(params);
    }

    fn screen_control(&mut self, control: ScreenControl) {
        self.model.screen_control(control);
    }

    fn query(&mut self, query: TerminalQuery) {
        (self.query)(self.model, query);
    }
}
