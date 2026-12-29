use std::ops::Range;

use crate::{Cell, Grid, GridError, MAX_CELLS, ReflowCursor, ReflowedLine, RowId};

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
}

impl ReflowedViewport {
    /// Recomputes a projection of the same logical lines at a different size.
    ///
    /// Returns an error without changing the previous projection if the new size cannot be used.
    pub fn set_size(&mut self, columns: usize, height: usize) -> Result<(), GridError> {
        let limit = layout_limit(columns, height)?;
        if self.columns == columns && self.height == height {
            return Ok(());
        }
        let mut pending = Vec::new();
        pending.try_reserve_exact(self.lines.len()).map_err(|_| GridError::OutOfMemory)?;
        let mut stored_rows = 0;
        let mut cursor = None;
        for entry in &self.lines {
            let rows = entry.line.layout_rows(columns)?;
            let first_row = stored_rows;
            stored_rows += rows.len();
            if stored_rows > limit {
                return Err(GridError::TooLarge);
            }
            if let Some(mut position) = entry.line.cursor_at_width(columns, &rows) {
                position.position.row += first_row;
                cursor = Some(position);
            }
            pending.push((first_row, rows));
        }
        let top =
            cursor.map_or(0, |cursor| cursor.position.row.saturating_sub(self.anchor_row.min(height - 1))).min(stored_rows.saturating_sub(height));
        for (entry, (first_row, rows)) in self.lines.iter_mut().zip(pending) {
            entry.first_row = first_row;
            entry.line.rows = rows;
            entry.line.columns = columns;
        }
        self.columns = columns;
        self.height = height;
        self.top = top;
        self.stored_rows = stored_rows;
        self.cursor = cursor.map(|mut cursor| {
            cursor.position.row -= top;
            cursor
        });
        Ok(())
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
}

impl Grid {
    /// Captures the active buffer and lays it out without mutating the running terminal.
    pub fn reflow_viewport(&self, columns: usize, height: usize) -> Result<ReflowedViewport, GridError> {
        layout_limit(columns, height)?;
        let mut viewport =
            ReflowedViewport { lines: Vec::new(), anchor_row: self.cursor.row, columns: 0, height: 0, top: 0, stored_rows: 0, cursor: None };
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
