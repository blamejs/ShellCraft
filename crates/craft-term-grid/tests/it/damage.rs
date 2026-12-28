use craft_term_grid::{Cell, Cursor, Grid, TerminalModel};

use super::write;

#[test]
fn repeated_updates_coalesce_and_cursor_changes_remain_independent() {
    let mut grid = Grid::new(12, 3, 1).unwrap();
    assert!(grid.changed_rows().eq([0, 1, 2]));
    grid.clear_row_damage();
    write(&mut grid, "\t\r\n\x08");
    assert_eq!(grid.changed_rows().count(), 0);
    assert_eq!(grid.cursor(), Cursor { row: 1, column: 0 });

    write(&mut grid, "abc\rD");
    assert!(grid.changed_rows().eq([1]));
    assert!(grid.changed_rows().eq([1]));
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('D')));
    grid.clear_row_damage();
    assert_eq!(grid.changed_rows().count(), 0);
}

#[test]
fn automatic_wrap_marks_both_the_wrapped_and_written_rows() {
    let mut grid = Grid::new(2, 3, 0).unwrap();
    write(&mut grid, "ab");
    grid.clear_row_damage();
    grid.print('c');
    assert!(grid.changed_rows().eq([0, 1]));
    assert_eq!(grid.row_wrapped(0), Some(true));
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('c')));
}

#[test]
fn a_scroll_invalidates_screen_coordinates_and_resets_to_sparse_damage() {
    let mut grid = Grid::new(3, 3, 2).unwrap();
    write(&mut grid, "a\r\nb\r\nc\r");
    grid.clear_row_damage();
    grid.line_feed();
    assert!(grid.changed_rows().eq([0, 1, 2]));
    assert_eq!(grid.cell(0, 0), Some(Cell::Single('b')));
    assert_eq!(grid.cell(2, 0), Some(Cell::Blank));
    grid.clear_row_damage();
    grid.print('d');
    assert!(grid.changed_rows().eq([2]));
    assert_eq!(grid.cell(2, 0), Some(Cell::Single('d')));
}

#[test]
fn sparse_rows_remain_ordered_across_machine_words() {
    let mut grid = Grid::new(4, 130, 0).unwrap();
    grid.clear_row_damage();
    grid.print('a');
    for _ in 0..63 {
        grid.line_feed();
    }
    write(&mut grid, "b\nc");
    for _ in 0..65 {
        grid.line_feed();
    }
    grid.carriage_return();
    grid.print('d');
    assert!(grid.changed_rows().eq([0, 63, 64, 129]));
}
