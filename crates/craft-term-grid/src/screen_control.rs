use std::ops::Range;

use craft_vt::{CursorMove, EraseRange, ScreenControl};

use crate::cell_style::CellStyle;
use crate::reflow::CursorAffinity;
use crate::{Cell, Cursor, TerminalGrid, next_row_id};

impl<const RENDITION: bool> TerminalGrid<RENDITION> {
    pub(super) fn apply_screen_control(&mut self, control: ScreenControl) {
        match control {
            ScreenControl::Move(movement) => self.move_cursor(movement),
            ScreenControl::EraseLine(range) => {
                self.pending_wrap = false;
                self.cursor_affinity = None;
                self.erase_line(self.cursor.row, range);
            }
            ScreenControl::EraseDisplay(range) => self.erase_display(range),
            ScreenControl::EraseHistory => self.erase_history(),
            ScreenControl::SetMargins { top, bottom } => self.set_margins(top, bottom),
            ScreenControl::SetOriginMode(origin_mode) => self.set_origin_mode(origin_mode),
            ScreenControl::SetAutoWrap(enabled) => self.set_auto_wrap(enabled),
            ScreenControl::ReverseIndex => {
                self.cursor_affinity = None;
                self.reverse_index();
            }
            ScreenControl::SaveCursor => self.save_cursor(),
            ScreenControl::RestoreCursor => self.restore_cursor(),
            ScreenControl::SwitchScreen { alternate, mode } => self.switch_screen(alternate, mode),
            ScreenControl::InsertCells(count) => self.shift_cells(count, true),
            ScreenControl::DeleteCells(count) => self.shift_cells(count, false),
            ScreenControl::EraseCells(count) => {
                self.pending_wrap = false;
                self.cursor_affinity = None;
                let columns = self.cursor.column..self.cell_edit_end(count);
                self.erase_columns(self.cursor.row, columns);
            }
            ScreenControl::InsertLines(count) => self.shift_lines(count, false),
            ScreenControl::DeleteLines(count) => self.shift_lines(count, true),
            ScreenControl::ScrollUp(count) | ScreenControl::ScrollDown(count) => {
                self.cursor_affinity = None;
                self.scroll_margin(count, matches!(control, ScreenControl::ScrollUp(_)));
            }
            ScreenControl::Tabs(tab) => self.apply_tab_control(tab),
            ScreenControl::HardReset => self.hard_reset(),
            ScreenControl::ScreenAlignment => self.screen_alignment(),
            ScreenControl::SoftReset => self.soft_reset(),
        }
    }

    pub(super) fn set_auto_wrap(&mut self, enabled: bool) {
        self.auto_wrap = enabled;
        self.pending_wrap &= enabled;
        if !enabled && self.active_cursor_affinity() == CursorAffinity::AfterEdge {
            self.cursor_affinity = None;
        }
    }

    #[cold]
    #[inline(never)]
    fn screen_alignment(&mut self) {
        self.screen.clear_resize_context();
        self.end_history_line();
        for row in 0..self.rows {
            let slot = self.screen_row(row);
            self.row_cells_mut(slot).fill(Cell::Single('E'));
            if RENDITION {
                self.screen.styles.clear_row_style(slot, self.columns, CellStyle::DEFAULT);
            }
            self.screen.wrap_at[slot] = None;
            self.screen.row_ids[slot] = next_row_id(&mut self.next_row_serial);
        }
        self.scroll_region.top = 0;
        self.scroll_region.bottom = self.rows - 1;
        self.set_cursor(0, 0);
        self.damage.mark_all();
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
        self.cursor_affinity = None;
        self.cursor_wide_trail_hidden = false;
    }

    fn erase_display(&mut self, range: EraseRange) {
        let range = match range {
            EraseRange::ToEnd if self.cursor == Cursor::default() => EraseRange::All,
            EraseRange::FromStart if self.cursor.row == self.rows - 1 && self.cursor.column == self.columns - 1 => EraseRange::All,
            range => range,
        };
        self.pending_wrap = false;
        self.cursor_affinity = None;
        if range == EraseRange::All {
            self.screen.clear_resize_context();
            self.end_history_line();
        }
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
        self.erase_columns(row, columns);
    }

    fn erase_columns(&mut self, row: usize, columns: Range<usize>) {
        let slot = self.screen_row(row);
        let cells = self.row_cells_mut(slot);
        let columns = complete_wide_cells(cells, columns);
        let erases_wrap = columns.end == cells.len();
        let erased = &mut cells[columns.clone()];
        let changed = erased.iter().any(|&cell| cell != Cell::Blank);
        if changed {
            erased.fill(Cell::Blank);
        }
        let style_changed = if !RENDITION {
            false
        } else if columns.start == 0 && erases_wrap {
            self.screen.styles.clear_row_style(slot, self.columns, self.erased_style)
        } else {
            self.screen.styles.erase_style(slot, self.columns, columns, self.erased_style)
        };
        let unwrapped = erases_wrap && self.screen.wrap_at[slot].is_some();
        if unwrapped {
            self.screen.wrap_at[slot] = None;
        }
        if changed || style_changed || unwrapped {
            self.damage.mark_row(row);
        }
    }

    fn cell_edit_end(&self, count: u16) -> usize {
        (self.cursor.column + usize::from(count.max(1))).min(self.columns)
    }

    fn shift_cells(&mut self, count: u16, insert: bool) {
        self.pending_wrap = false;
        self.cursor_affinity = None;
        let column = self.cursor.column;
        let end = self.cell_edit_end(count);
        let width = self.columns;
        let slot = self.screen_row(self.cursor.row);
        let cells = self.row_cells_mut(slot);
        let cut = if insert { width - (end - column) } else { end };
        let first = clear_split_cell(cells, column);
        let second = clear_split_cell(cells, cut);
        shift_line(cells, column..end, insert, Cell::Blank);
        if RENDITION {
            let edited = first.map_or(column, |edge| edge - 1)..width;
            let (retained, destination) = if insert { (column..second.map_or(cut, |edge| edge - 1), end) } else { (end..width, column) };
            self.screen.styles.shift_wrap_styles(slot, edited, retained, destination);
        }
        if RENDITION && let Some(styles) = self.screen.styles.style_for_change(slot, width, self.erased_style != CellStyle::DEFAULT) {
            for edge in [first, second].into_iter().flatten() {
                styles[edge - 1..=edge].fill(self.erased_style);
            }
            shift_line(styles, column..end, insert, self.erased_style);
        }
        self.screen.wrap_at[slot] = None;
        self.damage.mark_current();
    }
}

fn clear_split_cell(cells: &mut [Cell], boundary: usize) -> Option<usize> {
    if cells.get(boundary) == Some(&Cell::Continuation) {
        cells[boundary - 1..=boundary].fill(Cell::Blank);
        Some(boundary)
    } else {
        None
    }
}

fn shift_line<T: Copy>(line: &mut [T], range: Range<usize>, insert: bool, blank: T) {
    let retained = line.len() - range.len();
    if insert {
        line.copy_within(range.start..retained, range.end);
        line[range].fill(blank);
    } else {
        line.copy_within(range.end.., range.start);
        line[retained..].fill(blank);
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

#[cfg(test)]
mod tests {
    use craft_vt::rendition::{Color, Rendition};

    use crate::{
        RenditionGrid, TerminalModel,
        cell_style::{CellStyle, RowStyle},
    };

    #[test]
    fn cell_edits_keep_wrap_anchors_in_order_and_drop_split_wide_cells() -> Result<(), crate::GridError> {
        for (insert, count, expected) in
            [(true, 1, [(3, Color::Indexed(2)), (5, Color::Indexed(4))]), (false, 2, [(2, Color::Indexed(4)), (4, Color::Indexed(6))])]
        {
            let mut grid = RenditionGrid::new(8, 2, 0)?;
            for glyph in ['日', '文', '語', '月'] {
                grid.print(glyph);
            }
            grid.set_cursor(1, 0);
            grid.print('海');

            let edited = grid.screen_row(0);
            let other = grid.screen_row(1);
            for column in [0_u8, 2, 4, 6] {
                let style = CellStyle::from_rendition(Rendition { background: Color::Indexed(column), ..Rendition::default() });
                grid.screen.styles.remember_wrap_style(edited, usize::from(column), style)?;
            }
            let style = CellStyle::from_rendition(Rendition { background: Color::Indexed(7), ..Rendition::default() });
            grid.screen.styles.remember_wrap_style(other, 0, style)?;

            grid.set_cursor(0, 1);
            grid.shift_cells(count, insert);

            let anchors = |slot| {
                grid.screen.styles.wrap_anchors(slot).iter().map(|anchor| (anchor.column, anchor.style.rendition().background)).collect::<Vec<_>>()
            };
            assert_eq!(anchors(edited), expected);
            assert_eq!(anchors(other), [(0, Color::Indexed(7))]);
        }
        Ok(())
    }

    #[test]
    fn partial_erase_preserves_a_compact_rendition_span() -> Result<(), crate::GridError> {
        let mut grid = RenditionGrid::new(120, 3, 8)?;
        let color = Color::Rgb([12, 34, 56]);
        grid.set_rendition(Rendition { foreground: color, ..Rendition::default() });
        grid.set_cursor(0, 12);
        grid.print('文');
        grid.print('X');
        let slot = grid.screen_row(0);

        grid.clear_row_damage();
        grid.erase_columns(0, 15..120);
        assert_eq!(grid.changed_rows().collect::<Vec<_>>(), []);
        assert!(matches!(grid.screen.styles.row(slot, 120), RowStyle::Span { start: 12, end: 15, .. }));

        grid.erase_columns(0, 13..14);
        assert_eq!(grid.changed_rows().collect::<Vec<_>>(), [0]);
        assert!(matches!(grid.screen.styles.row(slot, 120), RowStyle::Span { start: 14, end: 15, .. }));
        assert_eq!(grid.rendition_runs(0).next().map(|(range, style)| (range, style.foreground)), Some((14..15, color)));

        let background = Rendition { background: Color::Indexed(4), ..Rendition::default() };
        grid.set_rendition(background);
        grid.erase_columns(0, 0..2);
        assert_eq!(grid.cell_rendition(0, 0), Some(background));
        assert_eq!(grid.cell_rendition(0, 2), Some(Rendition::default()));
        assert_eq!(grid.cell_rendition(0, 14).map(|style| style.foreground), Some(color));

        grid.clear_row_damage();
        grid.erase_columns(0, 0..2);
        assert_eq!(grid.changed_rows().collect::<Vec<_>>(), []);
        Ok(())
    }
}
