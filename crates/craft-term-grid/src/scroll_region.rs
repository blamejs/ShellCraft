use crate::{Cursor, TerminalGrid, TerminalModel};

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

impl<const RENDITION: bool> TerminalGrid<RENDITION> {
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

    pub(super) fn index(&mut self, continued_at_bottom: bool) {
        let Cursor { row, column } = self.cursor;
        if row == self.scroll_region.bottom {
            self.pending_wrap = false;
            if self.scroll_region.top == 0 && row == self.rows - 1 {
                self.scroll(continued_at_bottom);
            } else {
                self.shift_rows(self.scroll_region.top, row, 1, true, continued_at_bottom);
            }
        } else {
            self.set_cursor((row + 1).min(self.rows - 1), column);
        }
    }

    pub(super) fn reverse_index(&mut self) {
        let Cursor { row, column } = self.cursor;
        if row == self.scroll_region.top {
            self.pending_wrap = false;
            self.shift_rows(row, self.scroll_region.bottom, 1, false, false);
        } else {
            self.set_cursor(row.saturating_sub(1), column);
        }
    }

    pub(super) fn shift_lines(&mut self, count: u16, up: bool) {
        let ScrollRegion { top, bottom, .. } = self.scroll_region;
        let row = self.cursor.row;
        if (top..=bottom).contains(&row) {
            self.set_cursor(row, 0);
            self.shift_rows(row, bottom, usize::from(count.max(1)), up, false);
        }
    }

    pub(super) fn scroll_margin(&mut self, count: u16, up: bool) {
        let ScrollRegion { top, bottom, .. } = self.scroll_region;
        self.pending_wrap = false;
        if up && top == 0 && bottom == self.rows - 1 {
            let count = usize::from(count.max(1)).min(self.rows);
            if !RENDITION && count > 1 && self.scroll_plain_rows(count) {
                return;
            }
            for _ in 0..count {
                self.scroll(false);
            }
        } else {
            self.shift_rows(top, bottom, usize::from(count.max(1)), up, false);
        }
    }

    #[cold]
    #[inline(never)]
    fn scroll_plain_rows(&mut self, count: usize) -> bool {
        let screen = &self.screen;
        if self.alternate_active || screen.reordered_rows || !screen.above.row_ids.is_empty() || !screen.below.row_ids.is_empty() {
            return false;
        }
        let slots = screen.wrap_at.len();
        let capacity = self.primary_history.min(slots - self.rows);
        let retained = (screen.history_len + count).min(capacity);
        let discarded = screen.history_len + count - retained;
        let oldest = self.ring_slot(screen.top + slots - screen.history_len);
        // Keep per-row inheritance whenever a discarded row continues the logical line.
        if screen.wrap_at[oldest..].iter().chain(&screen.wrap_at).take(discarded).any(Option::is_some) {
            return false;
        }

        let blank = self.ring_slot(screen.top + self.rows);
        self.screen.top = self.ring_slot(screen.top + count);
        self.screen.history_len = retained;
        self.cursor_wide_trail_hidden = false;
        for offset in 0..count {
            self.blank_slot(self.ring_slot(blank + offset));
        }
        self.damage.mark_all();
        true
    }

    // This path starts at a wrap at the bottom of a partial region. A chunk leaves at
    // least one original row in place, so the generated rows never enter the removed range.
    pub(super) fn repeat_scroll_rows(&mut self, graphic: char, per_row: usize, remaining: usize) -> usize {
        let ScrollRegion { top, bottom, .. } = self.scroll_region;
        let rows = remaining.div_ceil(per_row).min(bottom - top);
        self.mark_wrap();

        let mut connected_above = self.wrap_before(top).is_some();
        for row in top..top + rows {
            let removed = self.screen_row(row);
            if self.screen.wrap_at[removed].is_none() {
                connected_above = false;
            } else if !connected_above {
                // Replay every inherited ID, including intermediate rows whose saved cursor
                // anchor may be transferred or invalidated before that row also scrolls away.
                let next = self.screen_row(row + 1);
                self.screen.inherit_row_id(next, self.screen.row_ids[removed]);
            }
        }
        if !connected_above {
            self.cut_wrap_before(top);
        }
        if RENDITION {
            self.screen.forget_wrap_styles_in_ring(top, rows);
        }
        self.rotate_rows(top, bottom, rows);
        for row in top..=bottom {
            self.damage.mark_row(row);
        }

        let written = remaining.min(rows * per_row);
        let mut left = written;
        for row in bottom + 1 - rows..=bottom {
            self.blank_screen_row(row);
            self.set_cursor(row, 0);
            let count = left.min(per_row);
            for _ in 0..count {
                self.print(graphic);
            }
            left -= count;
            if left != 0 {
                self.mark_wrap();
            }
        }
        written
    }

    fn shift_rows(&mut self, top: usize, bottom: usize, count: usize, up: bool, continued_at_bottom: bool) {
        self.cursor_wide_trail_hidden = false;
        let len = bottom - top + 1;
        let count = count.min(len);
        let mut surviving_line = None;
        let mut keeps_predecessor = false;
        let (first_removed, last_removed) = if up { (top, top + count - 1) } else { (bottom + 1 - count, bottom) };
        let continuation = if up && count < len {
            Some(top)
        } else if !continued_at_bottom && (bottom + 1 < self.rows || !self.screen.below.row_ids.is_empty()) {
            Some(bottom + 1)
        } else {
            None
        };
        if let Some(first) = continuation
            && self.screen.wrap_at[self.screen_row(last_removed)].is_some()
        {
            // A deleted head must start inside the removed range. A line connected through
            // its predecessor keeps that head without scanning any earlier rows.
            let head = (first_removed..last_removed).rev().find(|&row| self.screen.wrap_at[self.screen_row(row)].is_none()).map(|row| row + 1);
            let head_above = head.is_none() && self.wrap_before(first_removed).is_some();
            // Only a continuation moved up to the start can still connect to the predecessor.
            keeps_predecessor = first == top && head_above;
            if !head_above {
                surviving_line = Some((first, self.screen.row_ids[self.screen_row(head.unwrap_or(first_removed))]));
            }
        }
        if !keeps_predecessor {
            self.cut_wrap_before(top);
        }
        if count < len {
            let rotate_left = if up { count } else { len - count };
            self.rotate_rows(top, bottom, rotate_left);
            if !continued_at_bottom {
                // A surviving row's old continuation cannot cross a newly inserted blank.
                // A wrap that triggered the scroll deliberately continues on that row.
                let last_survivor = self.screen_row(if up { bottom - count } else { bottom });
                self.screen.wrap_at[last_survivor] = None;
            }
        }
        let first_blank = if up { bottom + 1 - count } else { top };
        for row in first_blank..first_blank + count {
            self.blank_screen_row(row);
        }
        if let Some((row, id)) = surviving_line {
            if row < self.rows {
                self.screen.inherit_row_id(self.screen_row(row), id);
            } else {
                self.screen.inherit_first_below_row_id(id);
            }
        }
        for row in top..=bottom {
            self.damage.mark_row(row);
        }
    }

    fn wrap_before(&self, row: usize) -> Option<std::num::NonZeroU32> {
        if let Some(previous) = row.checked_sub(1) {
            self.screen.wrap_at[self.screen_row(previous)]
        } else if let Some(slot) = self.screen.history_len.checked_sub(1).and_then(|last| self.history_row(last)) {
            self.screen.wrap_at[slot]
        } else {
            self.screen.above.wrap_at.last().copied().flatten()
        }
    }

    fn cut_wrap_before(&mut self, row: usize) {
        if let Some(previous) = row.checked_sub(1) {
            let slot = self.screen_row(previous);
            if self.screen.wrap_at[slot].take().is_some() {
                self.damage.mark_row(previous);
            }
        } else if let Some(slot) = self.screen.history_len.checked_sub(1).and_then(|last| self.history_row(last)) {
            self.screen.wrap_at[slot] = None;
        } else if let Some(wrap) = self.screen.above.wrap_at.last_mut() {
            *wrap = None;
        }
    }

    fn rotate_rows(&mut self, top: usize, bottom: usize, left: usize) {
        let first = self.ring_slot(self.screen.top + top);
        let last = self.ring_slot(self.screen.top + bottom);
        self.screen.reordered_rows = true;
        if first <= last {
            self.screen.row_order[first..=last].rotate_left(left);
        } else if left == 1 {
            for upper in top..bottom {
                self.swap_screen_rows(upper, upper + 1);
            }
        } else if left == bottom - top {
            for lower in (top + 1..=bottom).rev() {
                self.swap_screen_rows(lower - 1, lower);
            }
        } else {
            self.reverse_rows(top, top + left - 1);
            self.reverse_rows(top + left, bottom);
            self.reverse_rows(top, bottom);
        }
    }

    fn reverse_rows(&mut self, first: usize, last: usize) {
        for offset in 0..(last - first).div_ceil(2) {
            self.swap_screen_rows(first + offset, last - offset);
        }
    }

    fn swap_screen_rows(&mut self, first: usize, second: usize) {
        let first = self.ring_slot(self.screen.top + first);
        let second = self.ring_slot(self.screen.top + second);
        self.screen.row_order.swap(first, second);
    }

    fn blank_screen_row(&mut self, row: usize) {
        let slot = self.screen_row(row);
        self.blank_slot(slot);
    }
}
