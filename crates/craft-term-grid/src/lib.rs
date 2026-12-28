//! An allocation-free update path for a fixed-size terminal screen and bounded history.
//!
//! The caller owns the grid on one thread. It supplies printable characters and decoded controls.
//! The control rules follow the [terminal control-sequence reference](https://invisible-island.net/xterm/ctlseqs/ctlseqs.html).

mod damage;

use std::fmt;

use damage::RowDamage;
use unicode_width::UnicodeWidthChar;

mod feed;
mod screen_control;
mod scroll_region;

use scroll_region::ScrollRegion;

pub use feed::{OscTerminator, TerminalFeed, TerminalQuery};

const TAB_WIDTH: usize = 8;
const MAX_CELLS: usize = 1 << 26;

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
    fn carriage_return(&mut self);
    fn line_feed(&mut self);
    fn backspace(&mut self);
    fn tab(&mut self);
    /// Applies a cursor move or an erase within the current screen.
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

/// A fixed screen with a bounded ring of historical rows.
///
/// Printing copies at most two cells. A scroll rotates the row ring and clears one
/// newly exposed row. Neither action allocates. When history fills, additional
/// scrolls evict the oldest row.
pub struct Grid {
    columns: usize,
    rows: usize,
    cells: Vec<Cell>,
    wrapped: Vec<bool>,
    row_order: Vec<u32>,
    reordered_rows: bool,
    screen_top: usize,
    history_len: usize,
    cursor: Cursor,
    pending_wrap: bool,
    damage: RowDamage,
    scroll_region: ScrollRegion,
}

impl Grid {
    pub fn new(columns: usize, rows: usize, history: usize) -> Result<Self, GridError> {
        if columns == 0 || rows == 0 {
            return Err(GridError::Empty);
        }
        let total_rows = rows.checked_add(history).ok_or(GridError::TooLarge)?;
        let cell_count = columns.checked_mul(total_rows).filter(|&count| count <= MAX_CELLS).ok_or(GridError::TooLarge)?;
        let mut cells = Vec::new();
        cells.try_reserve_exact(cell_count).map_err(|_| GridError::OutOfMemory)?;
        let mut wrapped = Vec::new();
        wrapped.try_reserve_exact(total_rows).map_err(|_| GridError::OutOfMemory)?;
        let mut row_order = Vec::new();
        row_order.try_reserve_exact(total_rows).map_err(|_| GridError::OutOfMemory)?;
        cells.resize(cell_count, Cell::Blank);
        wrapped.resize(total_rows, false);
        // The cell cap also bounds the number of rows, even at one column.
        row_order.extend((0..total_rows).map(|slot| slot as u32));

        let damage = RowDamage::new(rows)?;
        let scroll_region = ScrollRegion::full(rows);
        Ok(Self {
            columns,
            rows,
            cells,
            wrapped,
            row_order,
            reordered_rows: false,
            screen_top: 0,
            history_len: 0,
            cursor: Cursor::default(),
            pending_wrap: false,
            damage,
            scroll_region,
        })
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

    fn screen_row(&self, row: usize) -> usize {
        self.physical_slot(self.ring_slot(self.screen_top + row))
    }

    fn history_row(&self, row: usize) -> Option<usize> {
        (row < self.history_len).then(|| self.physical_slot(self.ring_slot(self.screen_top + self.wrapped.len() - self.history_len + row)))
    }

    fn physical_slot(&self, logical_slot: usize) -> usize {
        if self.reordered_rows { self.row_order[logical_slot] as usize } else { logical_slot }
    }

    /// A slot computed from two in-range row indices crosses the ring boundary at most once.
    fn ring_slot(&self, index: usize) -> usize {
        let slots = self.wrapped.len();
        if index < slots { index } else { index - slots }
    }

    fn row_cells_mut(&mut self, slot: usize) -> &mut [Cell] {
        let start = slot * self.columns;
        &mut self.cells[start..start + self.columns]
    }

    fn scroll(&mut self) {
        self.screen_top = self.ring_slot(self.screen_top + 1);
        self.history_len = (self.history_len + 1).min(self.wrapped.len() - self.rows);
        let bottom = self.screen_row(self.rows - 1);
        self.row_cells_mut(bottom).fill(Cell::Blank);
        self.wrapped[bottom] = false;
        self.damage.mark_all();
    }

    fn wrap(&mut self) {
        let slot = self.screen_row(self.cursor.row);
        self.wrapped[slot] = true;
        self.damage.mark_current();
        self.line_feed();
        self.carriage_return();
    }
}

impl TerminalModel for Grid {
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
            self.wrap();
        }

        let slot = self.screen_row(self.cursor.row);
        let column = self.cursor.column;
        let row = self.row_cells_mut(slot);
        clear_cell(row, column);
        if width == 2 {
            clear_cell(row, column + 1);
            row[column] = Cell::Wide(c);
            row[column + 1] = Cell::Continuation;
        } else {
            row[column] = Cell::Single(c);
        }
        self.damage.mark_current();

        let after = column + width;
        self.pending_wrap = after == self.columns;
        self.cursor.column = after.min(self.columns - 1);
    }

    fn carriage_return(&mut self) {
        self.cursor.column = 0;
        self.pending_wrap = false;
    }

    fn line_feed(&mut self) {
        self.index();
    }

    fn backspace(&mut self) {
        self.cursor.column = self.cursor.column.saturating_sub(1);
        self.pending_wrap = false;
    }

    fn tab(&mut self) {
        let next = (self.cursor.column / TAB_WIDTH + 1) * TAB_WIDTH;
        self.cursor.column = next.min(self.columns - 1);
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
        (row < self.rows && column < self.columns).then(|| self.cells[self.screen_row(row) * self.columns + column])
    }

    fn row_wrapped(&self, row: usize) -> Option<bool> {
        (row < self.rows).then(|| self.wrapped[self.screen_row(row)])
    }

    fn history_len(&self) -> usize {
        self.history_len
    }

    fn history_cell(&self, row: usize, column: usize) -> Option<Cell> {
        if column >= self.columns {
            return None;
        }
        self.history_row(row).map(|slot| self.cells[slot * self.columns + column])
    }

    fn history_row_wrapped(&self, row: usize) -> Option<bool> {
        self.history_row(row).map(|slot| self.wrapped[slot])
    }
}

/// Overwriting either cell of a wide character clears the other cell as well.
fn clear_cell(row: &mut [Cell], column: usize) {
    match row[column] {
        Cell::Wide(_) => row[column + 1] = Cell::Blank,
        Cell::Continuation => row[column - 1] = Cell::Blank,
        Cell::Blank | Cell::Single(_) => {}
    }
    row[column] = Cell::Blank;
}
