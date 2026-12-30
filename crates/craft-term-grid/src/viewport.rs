use std::num::NonZeroU32;
use std::ops::Range;

use crate::damage::RowDamage;
use crate::reflow::{BufferView, CursorAffinity};
use crate::screen_buffer::{RetainedCursor, RetainedRows, SavedCursor, ScreenBuffer};
use crate::scroll_region::ScrollRegion;
use crate::{Cell, Cursor, GridError, MAX_CELLS, ReflowCursor, ReflowedLine, RowId, TerminalGrid, next_row_id};

struct ViewportLine {
    first_row: usize,
    line: ReflowedLine,
}

/// The result of reflowing a viewport and all of its retained rows.
///
/// Rows above and below the visible range remain available. This lets a resize preserve later
/// output when keeping the cursor visible requires placing the new viewport earlier in the buffer.
pub struct ReflowedViewport {
    lines: Vec<ViewportLine>,
    anchor_row: usize,
    columns: usize,
    height: usize,
    top: usize,
    stored_rows: usize,
    cursor: Option<ReflowCursor>,
    cursor_wide_trail: bool,
    cursor_affinity: CursorAffinity,
}

impl ReflowedViewport {
    /// Recomputes a projection of the same logical lines at a different size.
    ///
    /// Returns an error without changing the previous projection if the new size cannot be used.
    pub fn set_size(&mut self, columns: usize, height: usize) -> Result<(), GridError> {
        let limit = layout_limit(columns, height)?;
        if self.columns == columns {
            if self.height != height {
                let cursor = self.cursor.map(|mut cursor| {
                    cursor.position.row += self.top;
                    cursor
                });
                self.place_viewport(height, cursor);
            }
            return Ok(());
        }
        let mut pending = Vec::new();
        pending.try_reserve_exact(self.lines.len()).map_err(|_| GridError::OutOfMemory)?;
        let mut stored_rows = 0;
        let mut cursor = None;
        let mut cursor_wide_trail = false;
        let mut cursor_affinity = CursorAffinity::Natural;
        for entry in &self.lines {
            let rows = entry.line.layout_rows(columns)?;
            let first_row = stored_rows;
            stored_rows += rows.as_slice().len();
            if stored_rows > limit {
                return Err(GridError::TooLarge);
            }
            if let Some(mut position) = entry.line.cursor_at_width(columns, rows.as_slice()) {
                position.position.row += first_row;
                cursor = Some(position);
                cursor_wide_trail = entry.line.cursor_wide_trail();
                cursor_affinity = entry.line.cursor_affinity();
            }
            pending.push((first_row, rows));
        }
        for (entry, (first_row, rows)) in self.lines.iter_mut().zip(pending) {
            entry.first_row = first_row;
            entry.line.rows = rows;
            entry.line.columns = columns;
        }
        self.columns = columns;
        self.stored_rows = stored_rows;
        self.cursor_wide_trail = cursor_wide_trail;
        self.cursor_affinity = cursor_affinity;
        self.place_viewport(height, cursor);
        Ok(())
    }

    fn place_viewport(&mut self, height: usize, cursor: Option<ReflowCursor>) {
        let top = cursor
            .map_or(0, |cursor| cursor.position.row.saturating_sub(self.anchor_row.min(height - 1)))
            .min(self.stored_rows.saturating_sub(height));
        self.height = height;
        self.top = top;
        self.cursor = cursor.map(|mut cursor| {
            cursor.position.row -= top;
            cursor
        });
    }

    /// The part of the stored projection shown in the viewport.
    pub fn visible_rows(&self) -> Range<usize> {
        self.top..(self.top + self.height).min(self.stored_rows)
    }

    pub fn stored_rows(&self) -> usize {
        self.stored_rows
    }

    /// The cursor in viewport coordinates.
    pub fn cursor(&self) -> Option<ReflowCursor> {
        self.cursor
    }

    /// The stable identity of a stored row's logical line.
    pub fn stored_row_id(&self, row: usize) -> Option<RowId> {
        self.line_at(row).map(|line| line.line.id())
    }

    /// Copies a stored row from before, within, or after the viewport.
    pub fn copy_stored_row(&self, row: usize, cells: &mut [Cell]) -> bool {
        self.line_at(row).is_some_and(|line| line.line.copy_row(row - line.first_row, cells))
    }

    fn line_at(&self, row: usize) -> Option<&ViewportLine> {
        if row >= self.stored_rows {
            return None;
        }
        let line = self.lines.partition_point(|entry| entry.first_row <= row).checked_sub(1)?;
        self.lines.get(line)
    }

    fn materialize<const RENDITION: bool>(&self, primary_history: Option<usize>, serial: &mut u64) -> Result<ScreenBuffer, GridError> {
        let visible = self.visible_rows();
        let (history, actual_history, above) =
            primary_history.map_or((0, 0, visible.start), |capacity| (capacity.max(visible.start), visible.start, 0));
        let below = self.stored_rows - visible.end;
        let rows = history.checked_add(self.height).and_then(|rows| rows.checked_add(above + below)).ok_or(GridError::TooLarge)?;
        if rows > MAX_CELLS / self.columns {
            return Err(GridError::TooLarge);
        }
        let mut screen = ScreenBuffer::new(self.columns, self.height, history, serial, RENDITION)?;
        screen.top = actual_history;
        screen.history_len = actual_history;
        screen.above = RetainedRows::new(above, self.columns, RENDITION)?;
        screen.below = RetainedRows::new(below, self.columns, RENDITION)?;
        for entry in &self.lines {
            for offset in 0..entry.line.row_count() {
                let row = entry.first_row + offset;
                let wrap_at = entry.line.wrap_column(offset).and_then(|column| NonZeroU32::new(column as u32));
                let id = (offset == 0).then(|| entry.line.id());
                if (above..visible.end).contains(&row) {
                    let slot = row - above;
                    let start = slot * self.columns;
                    entry.line.copy_row(offset, &mut screen.cells[start..start + self.columns]);
                    if RENDITION {
                        entry.line.paint_row(offset, slot, &mut screen.styles)?;
                    }
                    screen.wrap_at[slot] = wrap_at;
                    if let Some(id) = id {
                        screen.row_ids[slot] = id;
                    }
                } else {
                    let (retained, slot) = if row < above { (&mut screen.above, row) } else { (&mut screen.below, row - visible.end) };
                    let start = slot * self.columns;
                    entry.line.copy_row(offset, &mut retained.cells[start..start + self.columns]);
                    if RENDITION {
                        entry.line.paint_row(offset, slot, &mut retained.styles)?;
                    }
                    retained.wrap_at.push(wrap_at);
                    retained.row_ids.push(id.unwrap_or_else(|| next_row_id(serial)));
                }
            }
        }
        Ok(screen)
    }

    fn project_saved_cursor(&self, view: BufferView<'_>, replacement: &ScreenBuffer) -> Result<SavedCursor, GridError> {
        let saved = view.saved_cursor;
        let fallback = SavedCursor { auto_wrap: saved.auto_wrap, rendition: saved.rendition, ..SavedCursor::default() };
        let Some((absolute, cursor, wide_trail, affinity)) = self.lines.iter().find_map(|entry| {
            entry.line.saved_cursor().map(|(cursor, wide_trail, affinity)| (entry.first_row + cursor.position.row, cursor, wide_trail, affinity))
        }) else {
            return Ok(fallback);
        };
        let visible = self.visible_rows();
        let retained = if visible.contains(&absolute) {
            None
        } else {
            let id = replacement.stored_row(absolute, self.columns, self.height).ok_or(GridError::Empty)?.id;
            Some(RetainedCursor { row: absolute, id })
        };
        Ok(SavedCursor {
            cursor: Cursor { row: absolute.saturating_sub(visible.start).min(self.height - 1), column: cursor.position.column },
            retained,
            auto_wrap: saved.auto_wrap,
            rendition: saved.rendition,
            pending_wrap: cursor.pending_wrap,
            affinity,
            wide_trail_hidden: self.columns == 1 && wide_trail,
            origin_mode: saved.origin_mode,
        })
    }
}

impl<const RENDITION: bool> TerminalGrid<RENDITION> {
    /// Captures the active buffer and lays it out without mutating the running terminal.
    pub fn reflow_viewport(&self, columns: usize, height: usize) -> Result<ReflowedViewport, GridError> {
        self.active_buffer_view().reflow_viewport(columns, height)
    }

    /// Prepares both terminal buffers at new dimensions without mutating this grid.
    ///
    /// The host can apply the PTY size before replacing the old grid, and can discard this
    /// replacement if the PTY rejects it.
    pub fn resized(&self, columns: usize, rows: usize) -> Result<Self, GridError> {
        let active = self.active_buffer_view();
        let saved = self.inactive_screen.saved_cursor;
        let inactive = BufferView::new(
            &self.inactive_screen,
            self.columns,
            self.rows,
            ReflowCursor { position: saved.cursor, pending_wrap: saved.pending_wrap },
            saved.wide_trail_hidden,
            saved.affinity,
        )
        .with_saved_cursor();
        let mut serial = self.next_row_serial;
        let primary_history = self.primary_history;
        let mut resize_buffer = |view: BufferView<'_>, primary: bool| -> Result<_, GridError> {
            let viewport = view.reflow_viewport(columns, rows)?;
            let mut buffer = viewport.materialize::<RENDITION>(primary.then_some(primary_history), &mut serial)?;
            buffer.saved_cursor = viewport.project_saved_cursor(view, &buffer)?;
            Ok((buffer, viewport.cursor(), viewport.cursor_wide_trail, viewport.cursor_affinity))
        };
        let (mut screen, cursor, cursor_wide_trail, affinity) = resize_buffer(active, !self.alternate_active)?;
        let (mut inactive_screen, _, _, _) = resize_buffer(inactive, self.alternate_active)?;
        if RENDITION && primary_history != 0 {
            let (primary, alternate) = if self.alternate_active { (&mut inactive_screen, &screen) } else { (&mut screen, &inactive_screen) };
            // Resize creates dormant wrap anchors. Reserve space here so a subsequent
            // hard reset can save the alternate rows without allocating while parsing output.
            primary.styles.reserve_wrap_styles_from(&alternate.styles)?;
        }
        let ReflowCursor { position, pending_wrap } = cursor.ok_or(GridError::Empty)?;
        let old_region = &self.scroll_region;
        let mut scroll_region = ScrollRegion::full(rows);
        if old_region.top != 0 || old_region.bottom != self.rows - 1 {
            let bottom = old_region.bottom.min(rows - 1);
            if old_region.top < bottom && (!old_region.origin_mode || (old_region.top..=bottom).contains(&position.row)) {
                scroll_region.top = old_region.top;
                scroll_region.bottom = bottom;
            }
        }
        scroll_region.origin_mode = old_region.origin_mode;
        Ok(Self {
            columns,
            rows,
            primary_history,
            next_row_serial: serial,
            screen,
            inactive_screen,
            alternate_active: self.alternate_active,
            auto_wrap: self.auto_wrap,
            cursor: position,
            rendition: self.rendition,
            style: self.style,
            erased_style: self.erased_style,
            style_active: self.style_active,
            pending_wrap,
            cursor_wide_trail_hidden: columns == 1 && cursor_wide_trail,
            cursor_affinity: (affinity != CursorAffinity::Natural).then_some((position, affinity)),
            damage: RowDamage::new(rows)?,
            scroll_region,
            tab_stops: self.tab_stops.resized(columns)?,
            last_graphic: self.last_graphic,
        })
    }
}

impl BufferView<'_> {
    pub(super) fn reflow_viewport(&self, columns: usize, height: usize) -> Result<ReflowedViewport, GridError> {
        layout_limit(columns, height)?;
        let mut viewport = ReflowedViewport {
            lines: Vec::new(),
            anchor_row: self.cursor.position.row,
            columns: 0,
            height: 0,
            top: 0,
            stored_rows: 0,
            cursor: None,
            cursor_wide_trail: false,
            cursor_affinity: CursorAffinity::Natural,
        };
        let mut row = 0;
        while let Some((line, next)) = self.capture_line(row)? {
            viewport.lines.try_reserve(1).map_err(|_| GridError::OutOfMemory)?;
            viewport.lines.push(ViewportLine { first_row: 0, line });
            row = next;
        }
        viewport.set_size(columns, height)?;
        Ok(viewport)
    }
}

fn layout_limit(columns: usize, height: usize) -> Result<usize, GridError> {
    if columns == 0 || height == 0 {
        return Err(GridError::Empty);
    }
    let limit = MAX_CELLS / columns;
    if height > limit {
        return Err(GridError::TooLarge);
    }
    Ok(limit)
}
