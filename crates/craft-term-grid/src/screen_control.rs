use std::ops::Range;

use craft_vt::{CursorMove, EraseRange, ScreenControl};

use crate::{Cell, Cursor, Grid};

impl Grid {
    pub(super) fn apply_screen_control(&mut self, control: ScreenControl) {
        match control {
            ScreenControl::Move(movement) => self.move_cursor(movement),
            ScreenControl::EraseLine(range) => {
                self.pending_wrap = false;
                self.erase_line(self.cursor.row, range);
            }
            ScreenControl::EraseDisplay(range) => self.erase_display(range),
            ScreenControl::EraseHistory => self.screen.history_len = 0,
            ScreenControl::SetMargins { top, bottom } => self.set_margins(top, bottom),
            ScreenControl::SetOriginMode(origin_mode) => self.set_origin_mode(origin_mode),
            ScreenControl::ReverseIndex => self.reverse_index(),
            ScreenControl::SaveCursor => self.save_cursor(),
            ScreenControl::RestoreCursor => self.restore_cursor(),
            ScreenControl::SwitchScreen { alternate, mode } => self.switch_screen(alternate, mode),
        }
    }

    fn move_cursor(&mut self, movement: CursorMove) {
        let Cursor { mut row, mut column } = self.cursor;
        match movement {
            CursorMove::Position { row: absolute_row, column: absolute_column } => {
                row = absolute_row.map_or(row, |row| self.scroll_region.absolute_row(usize::from(row)));
                column = absolute_column.map_or(column, usize::from);
            }
            CursorMove::Columns(count) => column = column.saturating_add_signed(count as isize),
            CursorMove::Rows { count, home_column } => {
                let (top, bottom) = self.scroll_region.relative_bounds(row, self.rows);
                row = row.saturating_add_signed(count as isize).clamp(top, bottom);
                if home_column {
                    column = 0;
                }
            }
        }
        self.set_cursor(row.min(self.rows - 1), column.min(self.columns - 1));
    }

    pub(super) fn set_cursor(&mut self, row: usize, column: usize) {
        if row != self.cursor.row {
            self.damage.leave_row(self.cursor.row);
        }
        self.cursor = Cursor { row, column };
        self.pending_wrap = false;
    }

    fn erase_display(&mut self, range: EraseRange) {
        self.pending_wrap = false;
        let cursor = self.cursor.row;
        let full_rows = match range {
            EraseRange::FromStart => 0..cursor,
            EraseRange::ToEnd => cursor + 1..self.rows,
            EraseRange::All => 0..self.rows,
        };
        for row in full_rows {
            self.erase_line(row, EraseRange::All);
        }
        if range != EraseRange::All {
            self.erase_line(cursor, range);
        }
    }

    fn erase_line(&mut self, row: usize, range: EraseRange) {
        let columns = match range {
            EraseRange::FromStart => 0..self.cursor.column + 1,
            EraseRange::ToEnd => self.cursor.column..self.columns,
            EraseRange::All => 0..self.columns,
        };
        let slot = self.screen_row(row);
        let cells = self.row_cells_mut(slot);
        let columns = complete_wide_cells(cells, columns);
        let erases_wrap = columns.end == cells.len();
        let erased = &mut cells[columns];
        let changed = erased.iter().any(|&cell| cell != Cell::Blank);
        if changed {
            erased.fill(Cell::Blank);
        }
        let unwrapped = erases_wrap && self.screen.wrapped[slot];
        if unwrapped {
            self.screen.wrapped[slot] = false;
        }
        if changed || unwrapped {
            self.damage.mark_row(row);
        }
    }
}

fn complete_wide_cells(cells: &[Cell], mut columns: Range<usize>) -> Range<usize> {
    if cells[columns.start] == Cell::Continuation {
        columns.start = columns.start.saturating_sub(1);
    }
    if matches!(cells[columns.end - 1], Cell::Wide(_)) {
        columns.end = (columns.end + 1).min(cells.len());
    }
    columns
}
