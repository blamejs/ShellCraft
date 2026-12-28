use crate::{Cell, Cursor, Grid};

pub(super) struct ScrollRegion {
    pub(super) top: usize,
    pub(super) bottom: usize,
    pub(super) origin_mode: bool,
}

impl ScrollRegion {
    pub(super) fn full(rows: usize) -> Self {
        Self { top: 0, bottom: rows - 1, origin_mode: false }
    }

    pub(super) fn absolute_row(&self, row: usize) -> usize {
        if self.origin_mode { self.top.saturating_add(row).min(self.bottom) } else { row }
    }

    pub(super) fn relative_bounds(&self, row: usize, rows: usize) -> (usize, usize) {
        let top = if row >= self.top { self.top } else { 0 };
        let bottom = if row <= self.bottom { self.bottom } else { rows - 1 };
        (top, bottom)
    }
}

impl Grid {
    /// The cursor coordinates used in a terminal position report.
    pub fn reported_cursor(&self) -> Cursor {
        let mut cursor = self.cursor;
        if self.scroll_region.origin_mode {
            cursor.row = cursor.row.saturating_sub(self.scroll_region.top);
        }
        cursor
    }

    pub(super) fn set_margins(&mut self, top: u16, bottom: Option<u16>) {
        let top = usize::from(top);
        let bottom = bottom.map_or(self.rows - 1, usize::from).min(self.rows - 1);
        if top < bottom {
            self.scroll_region.top = top;
            self.scroll_region.bottom = bottom;
            self.set_cursor(self.scroll_region.absolute_row(0), 0);
        }
    }

    pub(super) fn set_origin_mode(&mut self, enabled: bool) {
        self.scroll_region.origin_mode = enabled;
        self.set_cursor(self.scroll_region.absolute_row(0), 0);
    }

    pub(super) fn index(&mut self) {
        let Cursor { row, column } = self.cursor;
        if row == self.scroll_region.bottom {
            self.pending_wrap = false;
            if self.scroll_region.top == 0 && row == self.rows - 1 {
                self.scroll();
            } else {
                self.shift_region(true);
            }
        } else {
            self.set_cursor((row + 1).min(self.rows - 1), column);
        }
    }

    pub(super) fn reverse_index(&mut self) {
        let Cursor { row, column } = self.cursor;
        if row == self.scroll_region.top {
            self.pending_wrap = false;
            self.shift_region(false);
        } else {
            self.set_cursor(row.saturating_sub(1), column);
        }
    }

    fn shift_region(&mut self, up: bool) {
        let ScrollRegion { top, bottom, .. } = self.scroll_region;
        let first = self.ring_slot(self.screen.top + top);
        let last = self.ring_slot(self.screen.top + bottom);
        self.screen.reordered_rows = true;
        if first <= last {
            let rows = &mut self.screen.row_order[first..=last];
            if up {
                rows.rotate_left(1);
            } else {
                rows.rotate_right(1);
            }
        } else if up {
            for upper in top..bottom {
                self.swap_screen_rows(upper, upper + 1);
            }
        } else {
            for lower in (top + 1..=bottom).rev() {
                self.swap_screen_rows(lower - 1, lower);
            }
        }
        self.blank_screen_row(if up { bottom } else { top });
        for row in top..=bottom {
            self.damage.mark_row(row);
        }
    }

    fn swap_screen_rows(&mut self, first: usize, second: usize) {
        let first = self.ring_slot(self.screen.top + first);
        let second = self.ring_slot(self.screen.top + second);
        self.screen.row_order.swap(first, second);
    }

    fn blank_screen_row(&mut self, row: usize) {
        let slot = self.screen_row(row);
        self.row_cells_mut(slot).fill(Cell::Blank);
        self.screen.wrapped[slot] = false;
    }
}
