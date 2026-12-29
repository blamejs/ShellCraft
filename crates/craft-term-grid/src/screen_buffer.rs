use std::num::NonZeroU32;

use craft_vt::ScreenSwitch;

use crate::{Cell, Cursor, Grid, GridError, MAX_CELLS, RowId, next_row_id};

#[derive(Clone, Copy, Default)]
pub(super) struct SavedCursor {
    cursor: Cursor,
    pending_wrap: bool,
    origin_mode: bool,
}

pub(super) struct ScreenBuffer {
    pub(super) cells: Vec<Cell>,
    pub(super) wrap_at: Vec<Option<NonZeroU32>>,
    pub(super) row_ids: Vec<RowId>,
    pub(super) row_order: Vec<u32>,
    pub(super) reordered_rows: bool,
    pub(super) top: usize,
    pub(super) history_len: usize,
    saved_cursor: SavedCursor,
}

impl ScreenBuffer {
    pub(super) fn new(columns: usize, rows: usize, history: usize, serial: &mut u64) -> Result<Self, GridError> {
        let total_rows = rows.checked_add(history).ok_or(GridError::TooLarge)?;
        let cell_count = columns.checked_mul(total_rows).filter(|&count| count <= MAX_CELLS).ok_or(GridError::TooLarge)?;
        let mut cells = Vec::new();
        cells.try_reserve_exact(cell_count).map_err(|_| GridError::OutOfMemory)?;
        let mut wrap_at = Vec::new();
        wrap_at.try_reserve_exact(total_rows).map_err(|_| GridError::OutOfMemory)?;
        let mut row_order = Vec::new();
        row_order.try_reserve_exact(total_rows).map_err(|_| GridError::OutOfMemory)?;
        let mut row_ids = Vec::new();
        row_ids.try_reserve_exact(total_rows).map_err(|_| GridError::OutOfMemory)?;
        cells.resize(cell_count, Cell::Blank);
        wrap_at.resize(total_rows, None);
        row_ids.resize_with(total_rows, || next_row_id(serial));
        // The cell cap also bounds the number of rows, even at one column.
        row_order.extend((0..total_rows).map(|slot| slot as u32));
        Ok(Self { cells, wrap_at, row_ids, row_order, reordered_rows: false, top: 0, history_len: 0, saved_cursor: SavedCursor::default() })
    }

    fn clear(&mut self, serial: &mut u64) {
        self.cells.fill(Cell::Blank);
        self.wrap_at.fill(None);
        for id in &mut self.row_ids {
            *id = next_row_id(serial);
        }
    }
}

impl Grid {
    pub(super) fn save_cursor(&mut self) {
        self.screen.saved_cursor = SavedCursor { cursor: self.cursor, pending_wrap: self.pending_wrap, origin_mode: self.scroll_region.origin_mode };
    }

    pub(super) fn restore_cursor(&mut self) {
        let SavedCursor { cursor, pending_wrap, origin_mode } = self.screen.saved_cursor;
        self.scroll_region.origin_mode = origin_mode;
        let row = if origin_mode { cursor.row.clamp(self.scroll_region.top, self.scroll_region.bottom) } else { cursor.row };
        self.set_cursor(row, cursor.column);
        self.pending_wrap = pending_wrap;
    }

    pub(super) fn switch_screen(&mut self, alternate: bool, mode: ScreenSwitch) {
        if alternate && mode == ScreenSwitch::SaveCursorAndClear {
            self.save_cursor();
        } else if !alternate && self.alternate_active && mode == ScreenSwitch::ClearOnLeave {
            self.screen.clear(&mut self.next_row_serial);
        }
        if alternate != self.alternate_active {
            std::mem::swap(&mut self.screen, &mut self.inactive_screen);
            self.alternate_active = alternate;
            self.pending_wrap = false;
            self.damage.mark_all();
        }
        if mode == ScreenSwitch::SaveCursorAndClear {
            if alternate {
                self.screen.clear(&mut self.next_row_serial);
                self.pending_wrap = false;
                self.damage.mark_all();
            } else {
                self.restore_cursor();
            }
        }
    }
}
