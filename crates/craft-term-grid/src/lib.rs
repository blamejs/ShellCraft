//! An allocation-free update path for a fixed-size terminal screen and bounded history.
//!
//! The caller owns the grid on one thread. It supplies printable characters and decoded controls.
//! The control rules follow the [terminal control-sequence reference](https://invisible-island.net/xterm/ctlseqs/ctlseqs.html).

mod damage;

use std::fmt;
use std::num::NonZeroU32;
use std::ops::Range;

use craft_vt::SgrParams;
use damage::RowDamage;
use unicode_width::UnicodeWidthChar;

mod cell_style;
mod feed;
mod reflow;
mod screen_buffer;
mod screen_control;
mod scroll_region;
mod tab_stops;
mod viewport;

use cell_style::{CellStyle, RowStyle};
use screen_buffer::{ScreenBuffer, effective_wrap_column};
use scroll_region::ScrollRegion;
use tab_stops::TabStops;

pub use craft_vt::rendition::{Color as RenditionColor, Rendition, Underline as RenditionUnderline};
pub use feed::{OscTerminator, TerminalFeed, TerminalQuery};
pub use reflow::{ReflowCursor, ReflowedLine};
pub use viewport::ReflowedViewport;

const MAX_CELLS: usize = 1 << 26;
const STARTUP_AUTO_WRAP: bool = true;

/// A visible or historical terminal cell.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Cell {
    #[default]
    Blank,
    /// A character occupying one cell.
    Single(char),
    /// The leading cell of a two-cell character.
    Wide(char),
    /// The trailing cell of the preceding two-cell character.
    Continuation,
}

/// A cursor position in zero-based screen coordinates.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Cursor {
    pub row: usize,
    pub column: usize,
}

/// Session-local identity of a logical line, shared by its soft-wrapped rows.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RowId(u64);

fn next_row_id(serial: &mut u64) -> RowId {
    let id = RowId(*serial);
    *serial = serial.wrapping_add(1);
    id
}

/// Why a screen and its scrollback could not be allocated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GridError {
    Empty,
    TooLarge,
    OutOfMemory,
}

impl fmt::Display for GridError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "A terminal requires at least one row and one column",
            Self::TooLarge => "The terminal and its history exceed the cell limit",
            Self::OutOfMemory => "Unable to allocate the terminal and its history",
        })
    }
}

impl std::error::Error for GridError {}

/// The first-cut terminal actions and screen observations used by the session host.
pub trait TerminalModel {
    fn print(&mut self, c: char);
    /// Repeats the most recently printed graphic with the current rendition, bounded by the viewport.
    fn repeat_graphic(&mut self, _count: u16) {}
    fn carriage_return(&mut self);
    fn line_feed(&mut self);
    fn backspace(&mut self);
    fn tab(&mut self);
    /// Applies terminal text attributes to subsequent output.
    fn graphic_rendition(&mut self, _params: SgrParams<'_>) {}
    /// Applies cursor, erase or screen-buffer controls.
    fn screen_control(&mut self, _control: craft_vt::ScreenControl) {}
    fn columns(&self) -> usize;
    fn rows(&self) -> usize;
    fn cursor(&self) -> Cursor;
    fn cell(&self, row: usize, column: usize) -> Option<Cell>;
    /// Whether output continued on the next screen row through automatic wrapping.
    fn row_wrapped(&self, row: usize) -> Option<bool>;
    fn history_len(&self) -> usize;
    /// Historical rows are indexed oldest first.
    fn history_cell(&self, row: usize, column: usize) -> Option<Cell>;
    /// The wrapped flag of a historical row, indexed oldest first.
    fn history_row_wrapped(&self, row: usize) -> Option<bool>;
}

/// A scalar grid for callers that only need cell text and geometry.
pub type Grid = TerminalGrid<false>;

/// A grid that also retains SGR colors and attributes.
pub type RenditionGrid = TerminalGrid<true>;

/// A fixed screen with bounded scrollback and a selected rendition policy.
///
/// The primary buffer holds scrollback, and the alternate buffer holds only the viewport.
/// Printing and scrolling do not allocate. Use [`Grid`] for text and geometry, or
/// [`RenditionGrid`] to retain SGR colors and attributes with each row.
pub struct TerminalGrid<const RENDITION: bool> {
    columns: usize,
    rows: usize,
    primary_history: usize,
    next_row_serial: u64,
    screen: ScreenBuffer,
    inactive_screen: ScreenBuffer,
    alternate_active: bool,
    cursor: Cursor,
    auto_wrap: bool,
    rendition: Rendition,
    style: CellStyle,
    erased_style: CellStyle,
    style_active: bool,
    pending_wrap: bool,
    cursor_wide_trail_hidden: bool,
    // A resize can turn a right-margin caret into an interior position. Store its
    // affinity with that position, so an ordinary print invalidates it as it advances.
    cursor_affinity: Option<(Cursor, reflow::CursorAffinity)>,
    damage: RowDamage,
    scroll_region: ScrollRegion,
    tab_stops: TabStops,
    last_graphic: Option<char>,
}

impl<const RENDITION: bool> TerminalGrid<RENDITION> {
    pub fn new(columns: usize, rows: usize, history: usize) -> Result<Self, GridError> {
        if columns == 0 || rows == 0 {
            return Err(GridError::Empty);
        }
        let mut next_row_serial = 0;
        let screen = ScreenBuffer::new(columns, rows, history, &mut next_row_serial, RENDITION)?;
        let inactive_screen = ScreenBuffer::new(columns, rows, 0, &mut next_row_serial, RENDITION)?;
        let damage = RowDamage::new(rows)?;
        let scroll_region = ScrollRegion::full(rows);
        let tab_stops = TabStops::new(columns)?;
        Ok(Self {
            columns,
            rows,
            primary_history: history,
            next_row_serial,
            screen,
            inactive_screen,
            alternate_active: false,
            cursor: Cursor::default(),
            auto_wrap: STARTUP_AUTO_WRAP,
            rendition: Rendition::default(),
            style: CellStyle::DEFAULT,
            erased_style: CellStyle::DEFAULT,
            style_active: false,
            pending_wrap: false,
            cursor_wide_trail_hidden: false,
            cursor_affinity: None,
            damage,
            scroll_region,
            tab_stops,
            last_graphic: None,
        })
    }

    fn active_cursor_affinity(&self) -> reflow::CursorAffinity {
        use reflow::CursorAffinity::{AfterEdge, Natural, PendingAtTabStop};

        let affinity = self.cursor_affinity.filter(|&(position, _)| position == self.cursor).map_or(Natural, |(_, affinity)| affinity);
        match (self.pending_wrap, affinity) {
            (true, PendingAtTabStop) => PendingAtTabStop,
            (true, _) => AfterEdge,
            (false, PendingAtTabStop) => Natural,
            (false, affinity) => affinity,
        }
    }

    /// Yields changed visible row indices in screen order, once each.
    ///
    /// Each row includes its cells and wrapped flag. A new grid and a scroll both report all
    /// visible rows. The cursor is separate because it can move without changing any row.
    pub fn changed_rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.damage.rows(self.rows, self.cursor.row)
    }

    /// Clears accumulated row changes after the caller consumes them.
    ///
    /// Leave damage pending if the caller needs to retry. Collect or serialize row data and cursor
    /// position while the grid still represents the frame being prepared.
    pub fn clear_row_damage(&mut self) {
        self.damage.clear();
    }

    /// The number of columns before a soft wrap on a visible row, excluding unused padding.
    pub fn row_wrap_column(&self, row: usize) -> Option<usize> {
        let slot = (row < self.rows).then(|| self.screen_row(row))?;
        self.wrap_column_at_slot(slot)
    }

    /// The corresponding wrap column of a history row, with the oldest row first.
    pub fn history_wrap_column(&self, row: usize) -> Option<usize> {
        let slot = self.history_row(row)?;
        self.wrap_column_at_slot(slot)
    }

    fn wrap_column_at_slot(&self, slot: usize) -> Option<usize> {
        effective_wrap_column(&self.screen.cells[slot * self.columns..(slot + 1) * self.columns], self.screen.wrap_at[slot])
    }

    /// The logical-line identity for a visible row.
    pub fn row_id(&self, row: usize) -> Option<RowId> {
        if row >= self.rows {
            return None;
        }
        self.logical_row_id(self.screen.visible_start() + row)
    }

    /// The logical-line identity for a history row, with the oldest row first.
    pub fn history_row_id(&self, row: usize) -> Option<RowId> {
        if row >= self.screen.history_len {
            return None;
        }
        self.logical_row_id(self.screen.above.row_ids.len() + row)
    }

    fn logical_row_id(&self, row: usize) -> Option<RowId> {
        let start = self.screen.logical_line_start(row, self.columns, self.rows);
        self.screen.stored_row(start, self.columns, self.rows).map(|stored| stored.id)
    }

    fn stored_row_slot(&self, row: usize) -> usize {
        self.screen.stored_row_slot(row)
    }

    /// Text attributes associated with a visible cell, including a wide character's continuation.
    pub fn cell_rendition(&self, row: usize, column: usize) -> Option<Rendition> {
        (row < self.rows && column < self.columns).then(|| self.screen.styles.row(self.screen_row(row), self.columns).cell(column).rendition())
    }

    /// Nondefault rendition runs in a visible row, ordered by column.
    ///
    /// Returned ranges include wide-character continuation cells. Columns outside the runs use
    /// the default rendition. Reading a row outside the viewport returns no runs.
    pub fn rendition_runs(&self, row: usize) -> impl Iterator<Item = (Range<usize>, Rendition)> + '_ {
        let style = if row < self.rows { self.screen.styles.row(self.screen_row(row), self.columns) } else { RowStyle::Default };
        style.runs().map(|(columns, style)| (columns, style.rendition()))
    }

    /// Text attributes for a scrollback cell, with historical rows indexed oldest first.
    pub fn history_rendition(&self, row: usize, column: usize) -> Option<Rendition> {
        if column >= self.columns {
            return None;
        }
        self.history_row(row).map(|slot| self.screen.styles.row(slot, self.columns).cell(column).rendition())
    }

    fn set_rendition(&mut self, rendition: Rendition) {
        self.rendition = rendition;
        self.style = CellStyle::from_rendition(rendition);
        self.erased_style = self.style.erased();
        self.style_active = self.style != CellStyle::DEFAULT;
    }

    fn screen_row(&self, row: usize) -> usize {
        self.physical_slot(self.ring_slot(self.screen.top + row))
    }

    fn history_row(&self, row: usize) -> Option<usize> {
        (row < self.screen.history_len)
            .then(|| self.physical_slot(self.ring_slot(self.screen.top + self.screen.wrap_at.len() - self.screen.history_len + row)))
    }

    fn physical_slot(&self, logical_slot: usize) -> usize {
        if self.screen.reordered_rows { self.screen.row_order[logical_slot] as usize } else { logical_slot }
    }

    /// A slot computed from two in-range row indices crosses the ring boundary at most once.
    fn ring_slot(&self, index: usize) -> usize {
        let slots = self.screen.wrap_at.len();
        if index < slots { index } else { index - slots }
    }

    fn row_cells_mut(&mut self, slot: usize) -> &mut [Cell] {
        let start = slot * self.columns;
        &mut self.screen.cells[start..start + self.columns]
    }

    fn scroll(&mut self, continued_at_bottom: bool) {
        self.cursor_wide_trail_hidden = false;
        if !self.screen.above.row_ids.is_empty() || !self.screen.below.row_ids.is_empty() {
            if !continued_at_bottom {
                // An explicit scroll replaces the retained continuation with a blank row.
                let previous_bottom = self.screen_row(self.rows - 1);
                self.screen.wrap_at[previous_bottom] = None;
            }
            let continued = if self.screen.above.wrap_at.last().is_some_and(Option::is_some) { self.row_id(0) } else { None };
            self.screen.clear_resize_context();
            if let Some(id) = continued {
                let first = self.screen_row(0);
                self.screen.inherit_row_id(first, id);
            }
        }
        let slots = self.screen.wrap_at.len();
        let capacity = self.primary_history.min(slots - self.rows);
        if RENDITION && capacity != 0 && self.screen.styles.has_styled_cells() {
            let leaving_slot = self.screen_row(0);
            self.screen.styles.compact_retained_row(leaving_slot, self.columns);
        }
        let previous_history = self.screen.history_len;
        let history = (previous_history + 1).min(capacity);
        let discarded = previous_history + 1 - history;
        let inherit = if discarded == 0 {
            None
        } else {
            let previous = self.physical_slot(self.ring_slot(self.screen.top + slots - previous_history + discarded - 1));
            if self.screen.wrap_at[previous].is_none() {
                None
            } else if discarded == 1 {
                Some(self.screen.row_ids[previous])
            } else {
                self.logical_row_id(discarded - 1)
            }
        };
        self.screen.top = self.ring_slot(self.screen.top + 1);
        self.screen.history_len = history;
        let bottom = self.screen_row(self.rows - 1);
        self.blank_slot(bottom);
        if let Some(id) = inherit {
            // When the first row of a logical line leaves the ring, the remaining rows still
            // refer to that line rather than taking on the next physical row's identity.
            let oldest = self.stored_row_slot(0);
            self.screen.inherit_row_id(oldest, id);
        }
        self.damage.mark_all();
    }

    fn blank_slot(&mut self, slot: usize) {
        self.row_cells_mut(slot).fill(Cell::Blank);
        if RENDITION {
            self.screen.styles.clear_row_style(slot, self.columns, self.erased_style);
        }
        self.screen.wrap_at[slot] = None;
        self.screen.row_ids[slot] = next_row_id(&mut self.next_row_serial);
    }

    fn erase_history(&mut self) {
        if self.screen.history_len != 0 {
            let id = self.row_id(0);
            self.screen.history_len = 0;
            if let Some(id) = id {
                let oldest = self.screen_row(0);
                self.screen.inherit_row_id(oldest, id);
            }
        }
    }

    fn wrap(&mut self) {
        if self.cursor.row == self.rows - 1 && self.cursor.row != self.scroll_region.bottom {
            self.carriage_return();
            return;
        }
        self.mark_wrap();
        self.index(true);
        self.carriage_return();
    }

    #[inline]
    fn mark_wrap(&mut self) {
        let slot = self.screen_row(self.cursor.row);
        let column = if self.pending_wrap {
            // A saved wrap can have been restored beside padding left by a wide glyph.
            self.screen.wrap_at[slot].map_or(self.columns, |column| column.get() as usize)
        } else {
            self.cursor.column
        };
        self.screen.wrap_at[slot] = NonZeroU32::new(column as u32);
        self.damage.mark_current();
    }
}

impl<const RENDITION: bool> TerminalModel for TerminalGrid<RENDITION> {
    fn print(&mut self, c: char) {
        let width = if c.is_ascii() {
            if c.is_ascii_control() {
                return;
            }
            1
        } else {
            match c.width() {
                None | Some(0) => return,
                Some(1) => 1,
                Some(_) => 2.min(self.columns),
            }
        };
        if self.pending_wrap || self.cursor.column + width > self.columns {
            if !self.auto_wrap {
                return;
            }
            self.wrap();
        }

        let slot = self.screen_row(self.cursor.row);
        let column = self.cursor.column;
        let row = self.row_cells_mut(slot);
        let first = clear_wide_partner(row, column);
        let second = if width == 2 {
            let second = clear_wide_partner(row, column + 1);
            row[column] = Cell::Wide(c);
            row[column + 1] = Cell::Continuation;
            second
        } else {
            row[column] = Cell::Single(c);
            None
        };
        let after = column + width;
        if RENDITION && (self.style_active || self.screen.styles.has_styled_cells() && self.screen.styles.has_styled_row(slot)) {
            for sibling in [first, second].into_iter().flatten() {
                self.screen.styles.paint_style(slot, self.columns, sibling..sibling + 1, self.erased_style);
            }
            self.screen.styles.paint_style(slot, self.columns, column..after, self.style);
        }
        self.damage.mark_current();

        // A previous wrap was consumed above. A hidden wide trail only exists in one column,
        // so each successful write that can replace it also reaches the right edge.
        if after == self.columns {
            self.pending_wrap = self.auto_wrap;
            self.cursor_wide_trail_hidden = false;
            self.cursor_affinity = None;
        }
        self.cursor.column = after.min(self.columns - 1);
        self.last_graphic = Some(c);
    }

    #[cold]
    #[inline(never)]
    fn repeat_graphic(&mut self, count: u16) {
        if let Some(graphic) = self.last_graphic {
            let ScrollRegion { top, bottom, .. } = self.scroll_region;
            let full_screen = top == 0 && bottom + 1 == self.rows;
            let can_batch = self.auto_wrap && !full_screen && bottom - top > 1;
            let mut prune_full_screen = RENDITION && self.auto_wrap && full_screen;
            let width = graphic.width().unwrap_or(1).min(2).min(self.columns);
            let per_row = self.columns / width;
            let mut remaining = usize::from(count).min(self.rows * self.columns);
            while remaining != 0 {
                let column = self.cursor.column;
                if (prune_full_screen || can_batch && remaining > per_row)
                    && self.cursor.row == bottom
                    && (self.pending_wrap || column + width > self.columns)
                {
                    if can_batch {
                        remaining -= self.repeat_scroll_rows(graphic, per_row, remaining);
                        continue;
                    }
                    // Each wrap advances the ring by one and blanks its new bottom.
                    // The first scroll is immediate, then each fresh row takes per_row glyphs.
                    self.screen.forget_wrap_styles_in_ring(self.rows, remaining.div_ceil(per_row));
                    prune_full_screen = false;
                }

                self.print(graphic);
                if !self.auto_wrap && self.cursor.column == column {
                    break;
                }
                remaining -= 1;
            }
        }
    }

    fn carriage_return(&mut self) {
        self.cursor.column = 0;
        self.pending_wrap = false;
        self.cursor_wide_trail_hidden = false;
        self.cursor_affinity = None;
    }

    fn line_feed(&mut self) {
        self.cursor_affinity = None;
        self.index(false);
    }

    fn backspace(&mut self) {
        self.cursor.column = self.cursor.column.saturating_sub(1);
        self.pending_wrap = false;
        self.cursor_wide_trail_hidden = false;
        self.cursor_affinity = None;
    }

    fn tab(&mut self) {
        self.cursor.column = self.tab_stops.next(self.cursor.column, self.columns - 1);
        self.cursor_affinity = None;
        self.cursor_wide_trail_hidden = false;
    }

    #[cold]
    #[inline(never)]
    fn graphic_rendition(&mut self, params: SgrParams<'_>) {
        if RENDITION {
            let mut rendition = self.rendition;
            rendition.apply(params);
            self.set_rendition(rendition);
        }
    }

    fn screen_control(&mut self, control: craft_vt::ScreenControl) {
        self.apply_screen_control(control);
    }

    fn columns(&self) -> usize {
        self.columns
    }

    fn rows(&self) -> usize {
        self.rows
    }

    fn cursor(&self) -> Cursor {
        self.cursor
    }

    fn cell(&self, row: usize, column: usize) -> Option<Cell> {
        (row < self.rows && column < self.columns).then(|| self.screen.cells[self.screen_row(row) * self.columns + column])
    }

    fn row_wrapped(&self, row: usize) -> Option<bool> {
        (row < self.rows).then(|| self.screen.wrap_at[self.screen_row(row)].is_some())
    }

    fn history_len(&self) -> usize {
        self.screen.history_len
    }

    fn history_cell(&self, row: usize, column: usize) -> Option<Cell> {
        if column >= self.columns {
            return None;
        }
        self.history_row(row).map(|slot| self.screen.cells[slot * self.columns + column])
    }

    fn history_row_wrapped(&self, row: usize) -> Option<bool> {
        self.history_row(row).map(|slot| self.screen.wrap_at[slot].is_some())
    }
}

/// Overwriting either cell of a wide character clears the other cell as well.
fn clear_wide_partner(row: &mut [Cell], column: usize) -> Option<usize> {
    let sibling = match row[column] {
        Cell::Wide(_) => column + 1,
        Cell::Continuation => column - 1,
        Cell::Blank | Cell::Single(_) => return None,
    };
    row[sibling] = Cell::Blank;
    Some(sibling)
}

#[cfg(test)]
mod rendition_tests {
    use super::*;

    #[test]
    fn scrollback_keeps_compact_and_mixed_rendition_rows_exact() -> Result<(), GridError> {
        let mut grid = RenditionGrid::new(8, 2, 4)?;
        let red = Rendition { foreground: RenditionColor::Indexed(1), ..Rendition::default() };
        let green = Rendition { foreground: RenditionColor::Indexed(2), ..Rendition::default() };
        grid.set_rendition(red);
        for glyph in ['A', 'B', 'C'] {
            grid.print(glyph);
        }
        grid.set_cursor(0, 1);
        grid.set_rendition(green);
        grid.print('B');
        grid.set_cursor(0, 1);
        grid.set_rendition(red);
        grid.print('B');
        assert!(matches!(grid.screen.styles.row(grid.screen_row(0), 8), RowStyle::Dense(_)));

        grid.set_cursor(1, 0);
        grid.print('R');
        grid.set_rendition(green);
        grid.print('G');
        grid.line_feed();
        grid.line_feed();

        let uniform = grid.history_row(0).ok_or(GridError::Empty)?;
        let mixed = grid.history_row(1).ok_or(GridError::Empty)?;
        assert!(matches!(grid.screen.styles.row(uniform, 8), RowStyle::Span { start: 0, end: 3, .. }));
        assert!(matches!(grid.screen.styles.row(mixed, 8), RowStyle::Dense(_)));
        assert_eq!([grid.history_rendition(0, 0), grid.history_rendition(0, 2)], [Some(red), Some(red)]);
        assert_eq!([grid.history_rendition(1, 0), grid.history_rendition(1, 1)], [Some(red), Some(green)]);
        Ok(())
    }

    #[test]
    fn a_retained_color_span_can_preserve_a_default_gap() -> Result<(), GridError> {
        let mut grid = RenditionGrid::new(8, 2, 1)?;
        let red = Rendition { foreground: RenditionColor::Indexed(1), ..Rendition::default() };
        grid.set_rendition(red);
        grid.print('R');
        grid.set_cursor(0, 3);
        grid.print('R');
        grid.set_cursor(1, 0);
        grid.line_feed();

        let slot = grid.history_row(0).ok_or(GridError::Empty)?;
        let style = CellStyle::from_rendition(red);
        let row = grid.screen.styles.row(slot, 8);
        assert!(matches!(row, RowStyle::Separated { start: 0, gap_start: 1, gap_end: 3, end: 4, .. }));
        assert!(row.runs().eq([(0..1, style), (3..4, style)]));
        assert_eq!(grid.history_rendition(0, 2), Some(Rendition::default()));

        let restored = grid.resized(8, 3)?;
        assert_eq!(
            [restored.cell_rendition(0, 0), restored.cell_rendition(0, 2), restored.cell_rendition(0, 3)],
            [Some(red), Some(Rendition::default()), Some(red)]
        );
        Ok(())
    }
}
