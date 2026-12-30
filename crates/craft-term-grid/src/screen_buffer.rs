use std::num::NonZeroU32;

use craft_vt::rendition::Rendition;
use craft_vt::{ScreenSwitch, TabControl};

use crate::cell_style::{CellStyle, RowStyle, StylePlane, WrapAnchor};

use crate::reflow::CursorAffinity;
use crate::scroll_region::ScrollRegion;
use crate::{Cell, Cursor, GridError, MAX_CELLS, RowId, TerminalGrid, next_row_id};

#[derive(Clone, Copy)]
pub(super) struct SavedCursor {
    pub(super) cursor: Cursor,
    pub(super) rendition: Rendition,
    pub(super) retained: Option<RetainedCursor>,
    pub(super) auto_wrap: bool,
    pub(super) pending_wrap: bool,
    pub(super) affinity: CursorAffinity,
    pub(super) wide_trail_hidden: bool,
    pub(super) origin_mode: bool,
}

#[derive(Clone, Copy)]
pub(super) struct RetainedCursor {
    pub(super) row: usize,
    pub(super) id: RowId,
}

#[derive(Default)]
pub(super) struct RetainedRows {
    pub(super) cells: Vec<Cell>,
    pub(super) styles: StylePlane,
    pub(super) wrap_at: Vec<Option<NonZeroU32>>,
    pub(super) row_ids: Vec<RowId>,
}

pub(super) struct StoredRow<'a> {
    pub(super) cells: &'a [Cell],
    pub(super) style: RowStyle<'a>,
    pub(super) wrap_anchors: &'a [WrapAnchor],
    pub(super) wrap_at: Option<usize>,
    pub(super) id: RowId,
}

impl RetainedRows {
    pub(super) fn new(rows: usize, columns: usize, rendition: bool) -> Result<Self, GridError> {
        let mut retained = Self::default();
        let count = rows * columns;
        retained.cells.try_reserve_exact(count).map_err(|_| GridError::OutOfMemory)?;
        retained.cells.resize(count, Cell::Blank);
        if rendition {
            retained.styles = StylePlane::new(columns, rows)?;
        }
        retained.wrap_at.try_reserve_exact(rows).map_err(|_| GridError::OutOfMemory)?;
        retained.row_ids.try_reserve_exact(rows).map_err(|_| GridError::OutOfMemory)?;
        Ok(retained)
    }

    fn row(&self, slot: usize, columns: usize) -> Option<StoredRow<'_>> {
        let id = *self.row_ids.get(slot)?;
        let cells = &self.cells[slot * columns..(slot + 1) * columns];
        Some(StoredRow {
            cells,
            style: self.styles.row(slot, columns),
            wrap_anchors: self.styles.wrap_anchors(slot),
            wrap_at: effective_wrap_column(cells, self.wrap_at[slot]),
            id,
        })
    }

    pub(super) fn clear(&mut self) {
        self.cells.clear();
        self.styles.clear_rows();
        self.wrap_at.clear();
        self.row_ids.clear();
    }
}

impl Default for SavedCursor {
    fn default() -> Self {
        Self {
            cursor: Cursor::default(),
            rendition: Rendition::default(),
            retained: None,
            auto_wrap: crate::STARTUP_AUTO_WRAP,
            pending_wrap: false,
            affinity: CursorAffinity::Natural,
            wide_trail_hidden: false,
            origin_mode: false,
        }
    }
}

impl SavedCursor {
    fn forget_retained_position(&mut self) {
        self.retained = None;
        self.pending_wrap = false;
        self.affinity = CursorAffinity::Natural;
        self.wide_trail_hidden = false;
    }

    fn inherit_row_id(&mut self, row_id: &mut RowId, id: RowId) {
        let previous = std::mem::replace(row_id, id);
        if previous == id {
            return;
        }
        if let Some(anchor) = &mut self.retained {
            if anchor.id == previous {
                anchor.id = id;
            } else if anchor.id == id {
                // The old line head was removed. Its physical position cannot follow its ID.
                self.forget_retained_position();
            }
        }
    }
}

pub(super) struct ScreenBuffer {
    pub(super) cells: Vec<Cell>,
    pub(super) styles: StylePlane,
    pub(super) wrap_at: Vec<Option<NonZeroU32>>,
    pub(super) row_ids: Vec<RowId>,
    pub(super) row_order: Vec<u32>,
    pub(super) reordered_rows: bool,
    pub(super) top: usize,
    pub(super) history_len: usize,
    pub(super) above: RetainedRows,
    pub(super) below: RetainedRows,
    pub(super) saved_cursor: SavedCursor,
}

impl ScreenBuffer {
    pub(super) fn new(columns: usize, rows: usize, history: usize, serial: &mut u64, rendition: bool) -> Result<Self, GridError> {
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
        Ok(Self {
            cells,
            styles: if rendition { StylePlane::new(columns, total_rows)? } else { StylePlane::default() },
            wrap_at,
            row_ids,
            row_order,
            reordered_rows: false,
            top: 0,
            history_len: 0,
            above: RetainedRows::default(),
            below: RetainedRows::default(),
            saved_cursor: SavedCursor::default(),
        })
    }

    /// Removes anchors from a span of ring slots relative to the visible top.
    pub(super) fn forget_wrap_styles_in_ring(&mut self, start: usize, count: usize) {
        let capacity = self.row_order.len();
        let start = (self.top + start) % capacity;
        let slots = self.row_order[start..].iter().chain(&self.row_order).take(count.min(capacity));
        self.styles.forget_wrap_styles_in_slots(slots.map(|&slot| slot as usize));
    }

    pub(super) fn stored_row_slot(&self, row: usize) -> usize {
        let slots = self.wrap_at.len();
        let slot = (self.top + slots - self.history_len + row) % slots;
        if self.reordered_rows { self.row_order[slot] as usize } else { slot }
    }

    pub(super) fn stored_row(&self, row: usize, columns: usize, rows: usize) -> Option<StoredRow<'_>> {
        let Some(row) = row.checked_sub(self.above.row_ids.len()) else { return self.above.row(row, columns) };
        let ring_rows = self.history_len + rows;
        if row >= ring_rows {
            return self.below.row(row - ring_rows, columns);
        }
        let slot = self.stored_row_slot(row);
        let cells = &self.cells[slot * columns..(slot + 1) * columns];
        Some(StoredRow {
            cells,
            style: self.styles.row(slot, columns),
            wrap_anchors: self.styles.wrap_anchors(slot),
            wrap_at: effective_wrap_column(cells, self.wrap_at[slot]),
            id: self.row_ids[slot],
        })
    }

    pub(super) fn visible_start(&self) -> usize {
        self.above.row_ids.len() + self.history_len
    }

    pub(super) fn logical_line_start(&self, mut row: usize, columns: usize, rows: usize) -> usize {
        while let Some(previous) = row.checked_sub(1) {
            if self.stored_row(previous, columns, rows).is_none_or(|row| row.wrap_at.is_none()) {
                break;
            }
            row = previous;
        }
        row
    }

    pub(super) fn saved_position(&self, columns: usize, rows: usize) -> (SavedCursor, usize) {
        let mut saved = self.saved_cursor;
        let fallback = self.visible_start() + saved.cursor.row;
        let Some(anchor) = saved.retained else { return (saved, fallback) };
        let has_anchor = |row| self.stored_row(row, columns, rows).is_some_and(|stored| stored.id == anchor.id);
        if has_anchor(anchor.row) {
            return (saved, anchor.row);
        }
        // Output may shift the ring after resize. Match the retained row's identity before
        // trusting an old position, and use the saved viewport fallback after its eviction.
        if let Some(row) = (0..self.visible_start() + rows + self.below.row_ids.len()).find(|&row| has_anchor(row)) {
            return (saved, row);
        }
        saved.forget_retained_position();
        (saved, fallback)
    }

    pub(super) fn clear_resize_context(&mut self) {
        self.above.clear();
        self.below.clear();
    }

    pub(super) fn inherit_row_id(&mut self, slot: usize, id: RowId) {
        self.saved_cursor.inherit_row_id(&mut self.row_ids[slot], id);
    }

    pub(super) fn inherit_first_below_row_id(&mut self, id: RowId) {
        self.saved_cursor.inherit_row_id(&mut self.below.row_ids[0], id);
    }

    fn clear(&mut self, serial: &mut u64, columns: usize, fill: CellStyle) {
        self.cells.fill(Cell::Blank);
        self.styles.clear(columns, fill);
        self.wrap_at.fill(None);
        for id in &mut self.row_ids {
            *id = next_row_id(serial);
        }
        self.clear_resize_context();
    }
}

pub(super) fn effective_wrap_column(cells: &[Cell], column: Option<NonZeroU32>) -> Option<usize> {
    let column = column?.get() as usize;
    // A width-two glyph may leave padding at the margin. Text already there or written into
    // that column later remains part of the line.
    Some(if column < cells.len() && cells.last() != Some(&Cell::Blank) { cells.len() } else { column })
}

impl<const RENDITION: bool> TerminalGrid<RENDITION> {
    pub(super) fn save_cursor(&mut self) {
        self.screen.saved_cursor = SavedCursor {
            cursor: self.cursor,
            rendition: self.rendition,
            retained: None,
            auto_wrap: self.auto_wrap,
            pending_wrap: self.pending_wrap,
            affinity: self.active_cursor_affinity(),
            wide_trail_hidden: self.cursor_wide_trail_hidden,
            origin_mode: self.scroll_region.origin_mode,
        };
    }

    pub(super) fn restore_cursor(&mut self) {
        let SavedCursor { cursor, rendition, retained, auto_wrap, pending_wrap, affinity, wide_trail_hidden, origin_mode } = self.screen.saved_cursor;
        self.scroll_region.origin_mode = origin_mode;
        let row = if origin_mode { cursor.row.clamp(self.scroll_region.top, self.scroll_region.bottom) } else { cursor.row };
        self.set_cursor(row, cursor.column);
        self.auto_wrap = auto_wrap;
        if RENDITION {
            self.set_rendition(rendition);
        }
        if retained.is_none() && row == cursor.row {
            self.pending_wrap = pending_wrap;
            self.cursor_wide_trail_hidden = wide_trail_hidden;
            self.cursor_affinity = (affinity != CursorAffinity::Natural).then_some((self.cursor, affinity));
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn hard_reset(&mut self) {
        let from_alternate = self.alternate_active;
        // The first visible alternate row may continue a logical line retained above it.
        let alternate_head = if from_alternate { self.row_id(0) } else { None };
        self.switch_screen(false, ScreenSwitch::Preserve);
        if RENDITION {
            self.set_rendition(Rendition::default());
        }
        self.screen.saved_cursor = SavedCursor::default();
        self.inactive_screen.saved_cursor = SavedCursor::default();
        if from_alternate {
            self.save_alternate_viewport(alternate_head);
        } else {
            for _ in 0..self.rows {
                self.scroll(false);
            }
        }
        // Start a new logical line at the cleared viewport.
        self.end_history_line();
        self.inactive_screen.clear(&mut self.next_row_serial, self.columns, CellStyle::DEFAULT);
        self.scroll_region = ScrollRegion::full(self.rows);
        self.auto_wrap = crate::STARTUP_AUTO_WRAP;
        self.apply_tab_control(TabControl::Reset);
        self.set_cursor(0, 0);
        self.damage.mark_all();
    }

    #[cold]
    #[inline(never)]
    pub(super) fn soft_reset(&mut self) {
        self.scroll_region = ScrollRegion::full(self.rows);
        self.set_auto_wrap(crate::STARTUP_AUTO_WRAP);
        self.screen.saved_cursor = SavedCursor::default();
        if RENDITION {
            self.set_rendition(Rendition::default());
        }
    }

    fn save_alternate_viewport(&mut self, first_line: Option<RowId>) {
        self.screen.clear_resize_context();
        // The old shared history may wrap into the hidden primary viewport.
        self.end_history_line();
        if self.primary_history == 0 {
            self.screen.history_len = 0;
            for row in 0..self.rows {
                self.blank_slot(self.screen_row(row));
            }
            return;
        }

        for row in 0..self.rows {
            let source = &self.inactive_screen;
            let from = source.stored_row_slot(source.history_len + row);
            let to = self.screen_row(0);
            let from_start = from * self.columns;
            let to_start = to * self.columns;
            self.screen.cells[to_start..to_start + self.columns].copy_from_slice(&source.cells[from_start..from_start + self.columns]);
            self.screen.wrap_at[to] = source.wrap_at[from];
            self.screen.row_ids[to] = if row == 0 { first_line.unwrap_or(source.row_ids[from]) } else { source.row_ids[from] };
            if RENDITION {
                let styles = &mut self.screen.styles;
                styles.clear_row_style(to, self.columns, CellStyle::DEFAULT);
                for (range, style) in source.styles.row(from, self.columns).runs() {
                    styles.paint_style(to, self.columns, range, style);
                }
                styles.copy_reserved_wrap_styles(to, source.styles.wrap_anchors(from));
            }
            self.scroll(false);
        }
    }

    pub(super) fn end_history_line(&mut self) {
        if let Some(slot) = self.screen.history_len.checked_sub(1).and_then(|row| self.history_row(row)) {
            self.screen.wrap_at[slot] = None;
        }
    }

    pub(super) fn switch_screen(&mut self, alternate: bool, mode: ScreenSwitch) {
        if alternate && mode == ScreenSwitch::SaveCursorAndClear {
            self.save_cursor();
        } else if !alternate && self.alternate_active && mode == ScreenSwitch::ClearOnLeave {
            self.screen.clear(&mut self.next_row_serial, self.columns, self.erased_style);
        }
        if alternate != self.alternate_active {
            std::mem::swap(&mut self.screen, &mut self.inactive_screen);
            self.alternate_active = alternate;
            self.pending_wrap = false;
            self.cursor_affinity = None;
            self.cursor_wide_trail_hidden = false;
            self.damage.mark_all();
        }
        if mode == ScreenSwitch::SaveCursorAndClear {
            if alternate {
                self.screen.clear(&mut self.next_row_serial, self.columns, self.erased_style);
                self.pending_wrap = false;
                self.cursor_affinity = None;
                self.cursor_wide_trail_hidden = false;
                self.damage.mark_all();
            } else {
                self.restore_cursor();
            }
        }
    }
}
