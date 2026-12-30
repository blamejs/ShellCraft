use std::ops::Range;

use unicode_width::UnicodeWidthChar;

use crate::cell_style::{CellStyle, StylePlane};
use crate::screen_buffer::{SavedCursor, ScreenBuffer};
use crate::{Cell, Cursor, GridError, MAX_CELLS, RowId, TerminalGrid};

/// The cursor position relative to a reflowed logical line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReflowCursor {
    pub position: Cursor,
    pub pending_wrap: bool,
}

/// A logical line and its projection at a given terminal width.
///
/// Repeated layout uses the logical glyphs and the same cursor anchor, never the previous
/// projection. The right edge can therefore omit padding without losing text or a wide glyph.
pub struct ReflowedLine {
    id: RowId,
    cells: Vec<Cell>,
    styles: Vec<CellStyle>,
    wrap_styles: Vec<(usize, CellStyle)>,
    caret: Option<Caret>,
    saved_caret: Option<Caret>,
    pub(super) columns: usize,
    pub(super) rows: LayoutRows,
}

#[derive(Clone, Copy)]
struct Caret {
    cell: usize,
    within_wide: bool,
    affinity: CursorAffinity,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(super) enum CursorAffinity {
    #[default]
    Natural,
    AfterEdge,
    PendingAtTabStop,
    WidePadding,
}

pub(super) struct BufferView<'a> {
    pub(super) screen: &'a ScreenBuffer,
    pub(super) columns: usize,
    pub(super) rows: usize,
    pub(super) cursor: ReflowCursor,
    pub(super) cursor_wide_trail_hidden: bool,
    pub(super) cursor_affinity: CursorAffinity,
    pub(super) cursor_row: usize,
    pub(super) saved_cursor: SavedCursor,
    pub(super) saved_row: usize,
}

#[derive(Clone)]
pub(super) struct LineRow {
    cells: Range<usize>,
    used: usize,
}

pub(super) enum LayoutRows {
    Empty,
    One(LineRow),
    Many(Vec<LineRow>),
}

impl LayoutRows {
    pub(super) fn as_slice(&self) -> &[LineRow] {
        match self {
            Self::Empty => &[],
            Self::One(row) => std::slice::from_ref(row),
            Self::Many(rows) => rows,
        }
    }
}

impl ReflowedLine {
    /// The logical line's identity, shared by all rows of this projection.
    pub fn id(&self) -> RowId {
        self.id
    }

    pub fn row_count(&self) -> usize {
        self.rows.as_slice().len()
    }

    /// The used columns when this row continues on the following row.
    pub fn wrap_column(&self, row: usize) -> Option<usize> {
        let rows = self.rows.as_slice();
        (row < rows.len().saturating_sub(1)).then(|| rows[row].used)
    }

    /// Recomputes the projection. An error leaves the previous projection intact.
    pub fn set_columns(&mut self, columns: usize) -> Result<(), GridError> {
        self.rows = self.layout_rows(columns)?;
        self.columns = columns;
        Ok(())
    }

    pub(super) fn layout_rows(&self, columns: usize) -> Result<LayoutRows, GridError> {
        if columns == 0 {
            return Err(GridError::Empty);
        }
        let mut rows = LayoutRows::Empty;
        let mut start = 0;
        let mut used = 0;
        for (index, &cell) in self.cells.iter().enumerate() {
            let width = width_at(cell, columns);
            if used + width > columns {
                push_row(&mut rows, start..index, used, columns)?;
                start = index;
                used = 0;
            }
            used += width;
        }
        let end = self.cells.len();
        push_row(&mut rows, start..end, used, columns)?;
        if used == columns
            && [self.caret, self.saved_caret].into_iter().flatten().any(|caret| caret.cell == end && caret.affinity != CursorAffinity::AfterEdge)
        {
            push_row(&mut rows, end..end, 0, columns)?;
        }
        Ok(rows)
    }

    /// Copies one projected row to a viewport-width buffer.
    ///
    /// Returns `false` for a missing row or the wrong buffer width without modifying the buffer.
    pub fn copy_row(&self, row: usize, output: &mut [Cell]) -> bool {
        let Some(row) = self.rows.as_slice().get(row).filter(|_| output.len() == self.columns) else { return false };
        output.fill(Cell::Blank);
        let mut column = 0;
        for &cell in &self.cells[row.cells.clone()] {
            let width = width_at(cell, self.columns);
            output[column] = match (cell, width) {
                (Cell::Wide(glyph), 1) => Cell::Single(glyph),
                _ => cell,
            };
            if width == 2 {
                output[column + 1] = Cell::Continuation;
            }
            column += width;
        }
        true
    }

    pub(super) fn paint_row(&self, row: usize, slot: usize, target: &mut StylePlane) -> Result<(), GridError> {
        let rows = self.rows.as_slice();
        let projected = &rows[row];
        let range = projected.cells.clone();
        self.paint_glyphs(slot, range.clone(), target);
        if row + 1 < rows.len()
            && projected.used < self.columns
            && let Ok(index) = self.wrap_styles.binary_search_by_key(&range.end, |&(boundary, _)| boundary)
        {
            target.paint_style(slot, self.columns, projected.used..self.columns, self.wrap_styles[index].1);
        }
        let first = self.wrap_styles.partition_point(|&(boundary, _)| boundary < range.start);
        let mut column = 0;
        let mut previous = range.start;
        for &(boundary, style) in self.wrap_styles[first..].iter().take_while(|&&(boundary, _)| boundary < range.end) {
            if !matches!(self.cells[boundary], Cell::Wide(_)) {
                continue;
            }
            if boundary == range.start && row > 0 && rows[row - 1].used < self.columns {
                // This anchor is already visible as padding on the preceding row.
                continue;
            }
            column += self.cells[previous..boundary].iter().map(|&cell| width_at(cell, self.columns)).sum::<usize>();
            target.remember_wrap_style(slot, column, style)?;
            previous = boundary;
        }
        Ok(())
    }

    fn paint_glyphs(&self, slot: usize, range: Range<usize>, target: &mut StylePlane) {
        if range.start >= self.styles.len() {
            return;
        }
        let mut column = 0;
        let mut start = 0;
        let mut style = CellStyle::DEFAULT;
        for index in range {
            let next = self.styles.get(index).copied().unwrap_or(CellStyle::DEFAULT);
            if next != style {
                if style != CellStyle::DEFAULT {
                    target.paint_style(slot, self.columns, start..column, style);
                }
                start = column;
                style = next;
            }
            column += width_at(self.cells[index], self.columns);
        }
        if style != CellStyle::DEFAULT {
            target.paint_style(slot, self.columns, start..column, style);
        }
    }

    /// The current projection of the original cursor, if it was on this logical line.
    pub fn cursor(&self) -> Option<ReflowCursor> {
        self.cursor_at_width(self.columns, self.rows.as_slice())
    }

    pub(super) fn cursor_wide_trail(&self) -> bool {
        self.caret.is_some_and(|caret| caret.within_wide)
    }

    pub(super) fn cursor_affinity(&self) -> CursorAffinity {
        self.caret.map_or(CursorAffinity::Natural, |caret| caret.affinity)
    }

    pub(super) fn saved_cursor(&self) -> Option<(ReflowCursor, bool, CursorAffinity)> {
        let caret = self.saved_caret?;
        self.project_caret(caret, self.columns, self.rows.as_slice()).map(|position| (position, caret.within_wide, caret.affinity))
    }

    pub(super) fn cursor_at_width(&self, columns: usize, rows: &[LineRow]) -> Option<ReflowCursor> {
        self.project_caret(self.caret?, columns, rows)
    }

    fn project_caret(&self, caret: Caret, columns: usize, rows: &[LineRow]) -> Option<ReflowCursor> {
        let (row, cells) = rows.iter().enumerate().find(|(index, row)| {
            let keep_previous = match caret.affinity {
                CursorAffinity::Natural | CursorAffinity::PendingAtTabStop => false,
                CursorAffinity::AfterEdge => true,
                CursorAffinity::WidePadding => row.used < columns,
            };
            caret.cell < row.cells.end || (caret.cell == row.cells.end && (keep_previous || *index == rows.len() - 1))
        })?;
        let column = self.cells[cells.cells.start..caret.cell].iter().map(|&cell| width_at(cell, columns)).sum::<usize>()
            + usize::from(caret.within_wide && columns > 1);
        let margin_gap = row + 1 < rows.len() && caret.cell == cells.cells.end && cells.used < columns;
        let pending_wrap =
            caret.affinity == CursorAffinity::PendingAtTabStop || caret.affinity == CursorAffinity::AfterEdge && (column == columns || margin_gap);
        let column = if margin_gap { columns - 1 } else { column.min(columns - 1) };
        Some(ReflowCursor { position: Cursor { row, column }, pending_wrap })
    }
}

impl<const RENDITION: bool> TerminalGrid<RENDITION> {
    /// Captures the logical line containing a stored row and projects it at a new width.
    ///
    /// Indices start with the oldest history row, followed by the visible viewport.
    /// A logical line may extend into rows retained outside that range by a resize.
    pub fn reflow_line(&self, row: usize, columns: usize) -> Result<Option<ReflowedLine>, GridError> {
        if row >= self.screen.history_len + self.rows {
            return Ok(None);
        }
        let stored_row = self.screen.above.row_ids.len() + row;
        let Some((mut line, _)) = self.active_buffer_view().capture_line(stored_row)? else { return Ok(None) };
        line.set_columns(columns)?;
        Ok(Some(line))
    }

    pub(super) fn active_buffer_view(&self) -> BufferView<'_> {
        BufferView::new(
            &self.screen,
            self.columns,
            self.rows,
            ReflowCursor { position: self.cursor, pending_wrap: self.pending_wrap },
            self.cursor_wide_trail_hidden,
            self.active_cursor_affinity(),
        )
    }
}

impl<'a> BufferView<'a> {
    pub(super) fn new(
        screen: &'a ScreenBuffer,
        columns: usize,
        rows: usize,
        cursor: ReflowCursor,
        cursor_wide_trail_hidden: bool,
        cursor_affinity: CursorAffinity,
    ) -> Self {
        let (saved_cursor, saved_row) = screen.saved_position(columns, rows);
        let cursor_row = screen.visible_start() + cursor.position.row;
        Self { screen, columns, rows, cursor, cursor_wide_trail_hidden, cursor_affinity, cursor_row, saved_cursor, saved_row }
    }

    pub(super) fn with_saved_cursor(self) -> Self {
        let saved = self.saved_cursor;
        Self {
            cursor: ReflowCursor { position: saved.cursor, pending_wrap: saved.pending_wrap },
            cursor_wide_trail_hidden: saved.wide_trail_hidden,
            cursor_affinity: saved.affinity,
            cursor_row: self.saved_row,
            ..self
        }
    }

    pub(super) fn capture_line(&self, row: usize) -> Result<Option<(ReflowedLine, usize)>, GridError> {
        let end = self.screen.visible_start() + self.rows + self.screen.below.row_ids.len();
        if row >= end {
            return Ok(None);
        }
        let start = self.screen.logical_line_start(row, self.columns, self.rows);
        let id = self.screen.stored_row(start, self.columns, self.rows).ok_or(GridError::Empty)?.id;
        let saved = self.saved_cursor;
        let (cursor_position, cursor_affinity) = capture_position(self.cursor, self.cursor_affinity, self.columns);
        let (saved_position, saved_affinity) =
            capture_position(ReflowCursor { position: saved.cursor, pending_wrap: saved.pending_wrap }, saved.affinity, self.columns);
        let mut cells = Vec::new();
        let mut styles = Vec::new();
        let mut wrap_styles = Vec::new();
        let mut visible_padding = None;
        let mut caret = None;
        let mut saved_caret = None;
        let mut next = start;
        for row in start..end {
            let stored = self.screen.stored_row(row, self.columns, self.rows).ok_or(GridError::Empty)?;
            let physical = stored.cells;
            let cursor = (row == self.cursor_row).then_some(cursor_position);
            let saved_column = (row == self.saved_row).then_some(saved_position);
            let styled_columns = stored.style.used();
            let used = stored.wrap_at.unwrap_or_else(|| {
                physical
                    .iter()
                    .rposition(|&cell| cell != Cell::Blank)
                    .map_or(0, |column| column + 1)
                    .max(cursor.unwrap_or(0))
                    .max(saved_column.unwrap_or(0))
                    .max(styled_columns)
            });
            let has_wide_padding = stored.wrap_at.is_some_and(|wrap| wrap < self.columns);
            cells.try_reserve(used).map_err(|_| GridError::OutOfMemory)?;
            if let Some(column) = cursor {
                caret = Some(capture_caret(&physical[..used], cells.len(), column, cursor_affinity, self.cursor_wide_trail_hidden, has_wide_padding));
            }
            if let Some(column) = saved_column {
                saved_caret = Some(capture_caret(&physical[..used], cells.len(), column, saved_affinity, saved.wide_trail_hidden, has_wide_padding));
            }
            let styled = styled_columns.min(used);
            if styled != 0 {
                styles.try_reserve(cells.len() - styles.len() + styled).map_err(|_| GridError::OutOfMemory)?;
                styles.resize(cells.len(), CellStyle::DEFAULT);
                styles.extend(
                    physical[..styled]
                        .iter()
                        .enumerate()
                        .filter(|&(_, &cell)| cell != Cell::Continuation)
                        .map(|(column, _)| stored.style.cell(column)),
                );
            }
            let mut boundary = cells.len();
            let mut preceding_column = 0;
            for anchor in stored.wrap_anchors.iter().take_while(|anchor| anchor.column < used) {
                boundary += physical[preceding_column..anchor.column].iter().filter(|&&cell| cell != Cell::Continuation).count();
                if visible_padding != Some(boundary) {
                    wrap_styles.try_reserve(1).map_err(|_| GridError::OutOfMemory)?;
                    wrap_styles.push((boundary, anchor.style));
                }
                preceding_column = anchor.column;
            }
            cells.extend(physical[..used].iter().copied().filter_map(logical_cell));
            visible_padding = has_wide_padding.then_some(cells.len());
            if let Some(boundary) = visible_padding {
                // Wide glyphs leave one physical column unused without adding a logical cell.
                let padding_style = stored.style.cell(self.columns - 1);
                if padding_style != CellStyle::DEFAULT {
                    wrap_styles.try_reserve(1).map_err(|_| GridError::OutOfMemory)?;
                    wrap_styles.push((boundary, padding_style));
                }
            }
            next = row + 1;
            if stored.wrap_at.is_none() {
                break;
            }
        }
        let layout = ReflowedLine { id, cells, styles, wrap_styles, caret, saved_caret, columns: 0, rows: LayoutRows::Empty };
        Ok(Some((layout, next)))
    }
}

fn capture_position(cursor: ReflowCursor, affinity: CursorAffinity, columns: usize) -> (usize, CursorAffinity) {
    let column = cursor.position.column;
    // A backward tab moves the caret away from the edge without consuming the next glyph's wrap.
    // Anchor that caret at the tab stop rather than one cell past its current position.
    if cursor.pending_wrap {
        if column + 1 < columns || affinity == CursorAffinity::PendingAtTabStop {
            return (column, CursorAffinity::PendingAtTabStop);
        }
        return (column + 1, CursorAffinity::AfterEdge);
    }
    let affinity = if affinity == CursorAffinity::PendingAtTabStop { CursorAffinity::Natural } else { affinity };
    (column, affinity)
}

fn capture_caret(
    row: &[Cell],
    earlier_cells: usize,
    column: usize,
    affinity: CursorAffinity,
    hidden_wide_trail: bool,
    has_wide_padding: bool,
) -> Caret {
    let affinity =
        if affinity == CursorAffinity::Natural && has_wide_padding && column >= row.len() { CursorAffinity::WidePadding } else { affinity };
    let column = column.min(row.len());
    let continuation = row.get(column) == Some(&Cell::Continuation);
    let hidden_trail = hidden_wide_trail
        && affinity != CursorAffinity::AfterEdge
        && row.get(column).copied().and_then(logical_cell).is_some_and(|cell| matches!(cell, Cell::Wide(_)));
    let within_wide = continuation || hidden_trail;
    let previous_cells = row[..column].iter().filter(|&&cell| cell != Cell::Continuation).count();
    Caret {
        cell: earlier_cells + previous_cells.saturating_sub(usize::from(continuation)),
        within_wide,
        // Output can put a wide glyph across a saved interior position after a resize.
        affinity: if within_wide && affinity != CursorAffinity::PendingAtTabStop { CursorAffinity::Natural } else { affinity },
    }
}

fn logical_cell(cell: Cell) -> Option<Cell> {
    match cell {
        Cell::Continuation => None,
        Cell::Single(glyph) if !glyph.is_ascii() && glyph.width().is_some_and(|width| width > 1) => Some(Cell::Wide(glyph)),
        _ => Some(cell),
    }
}

fn width_at(cell: Cell, columns: usize) -> usize {
    if matches!(cell, Cell::Wide(_)) { 2.min(columns) } else { 1 }
}

fn push_row(rows: &mut LayoutRows, cells: Range<usize>, used: usize, columns: usize) -> Result<(), GridError> {
    if rows.as_slice().len() >= MAX_CELLS / columns {
        return Err(GridError::TooLarge);
    }
    let row = LineRow { cells, used };
    match rows {
        LayoutRows::Empty => *rows = LayoutRows::One(row),
        LayoutRows::One(first) => {
            let mut wrapped = Vec::new();
            wrapped.try_reserve(2).map_err(|_| GridError::OutOfMemory)?;
            wrapped.push(first.clone());
            wrapped.push(row);
            *rows = LayoutRows::Many(wrapped);
        }
        LayoutRows::Many(rows) => {
            rows.try_reserve(1).map_err(|_| GridError::OutOfMemory)?;
            rows.push(row);
        }
    }
    Ok(())
}
