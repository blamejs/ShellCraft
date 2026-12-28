use craft_vt::ScreenSwitch;

use crate::{Cell, Cursor, Grid, GridError, MAX_CELLS};

#[derive(Clone, Copy)]
struct SavedCursor {
    cursor: Cursor,
    auto_wrap: bool,
    pending_wrap: bool,
    origin_mode: bool,
}

impl Default for SavedCursor {
    fn default() -> Self {
        Self { cursor: Cursor::default(), auto_wrap: true, pending_wrap: false, origin_mode: false }
    }
}

pub(super) struct ScreenBuffer {
    pub(super) cells: Vec<Cell>,
    pub(super) wrapped: Vec<bool>,
    pub(super) row_order: Vec<u32>,
    pub(super) reordered_rows: bool,
    pub(super) top: usize,
    pub(super) history_len: usize,
    saved_cursor: SavedCursor,
}

impl ScreenBuffer {
    pub(super) fn new(columns: usize, rows: usize, history: usize) -> Result<Self, GridError> {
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
        Ok(Self { cells, wrapped, row_order, reordered_rows: false, top: 0, history_len: 0, saved_cursor: SavedCursor::default() })
    }

    fn clear(&mut self) {
        self.cells.fill(Cell::Blank);
        self.wrapped.fill(false);
    }
}

impl Grid {
    pub(super) fn save_cursor(&mut self) {
        self.screen.saved_cursor = SavedCursor {
            cursor: self.cursor,
            auto_wrap: self.auto_wrap,
            pending_wrap: self.pending_wrap,
            origin_mode: self.scroll_region.origin_mode,
        };
    }

    pub(super) fn restore_cursor(&mut self) {
        let SavedCursor { cursor, auto_wrap, pending_wrap, origin_mode } = self.screen.saved_cursor;
        self.scroll_region.origin_mode = origin_mode;
        let row = if origin_mode { cursor.row.clamp(self.scroll_region.top, self.scroll_region.bottom) } else { cursor.row };
        self.set_cursor(row, cursor.column);
        self.auto_wrap = auto_wrap;
        self.pending_wrap = pending_wrap;
    }

    pub(super) fn switch_screen(&mut self, alternate: bool, mode: ScreenSwitch) {
        if alternate && mode == ScreenSwitch::SaveCursorAndClear {
            self.save_cursor();
        } else if !alternate && self.alternate_active && mode == ScreenSwitch::ClearOnLeave {
            self.screen.clear();
        }
        if alternate != self.alternate_active {
            std::mem::swap(&mut self.screen, &mut self.inactive_screen);
            self.alternate_active = alternate;
            self.pending_wrap = false;
            self.damage.mark_all();
        }
        if mode == ScreenSwitch::SaveCursorAndClear {
            if alternate {
                self.screen.clear();
                self.pending_wrap = false;
                self.damage.mark_all();
            } else {
                self.restore_cursor();
            }
        }
    }
}
