mod damage;

use craft_term_grid::{Cell, Cursor, Grid, GridError, TerminalModel};

fn write(grid: &mut impl TerminalModel, text: &str) {
    for c in text.chars() {
        match c {
            '\r' => grid.carriage_return(),
            '\n' => grid.line_feed(),
            '\x08' => grid.backspace(),
            '\t' => grid.tab(),
            _ => grid.print(c),
        }
    }
}

#[test]
fn construction_rejects_empty_and_oversized_dimensions() {
    assert!(matches!(Grid::new(0, 3, 0), Err(GridError::Empty)));
    assert!(matches!(Grid::new(4, usize::MAX, 1), Err(GridError::TooLarge)));
    assert!(matches!(Grid::new(usize::MAX, 2, 0), Err(GridError::TooLarge)));
}

#[test]
fn filling_the_last_column_wraps_on_the_next_print() -> Result<(), GridError> {
    let mut grid = Grid::new(3, 2, 0)?;
    assert_eq!((grid.columns(), grid.rows()), (3, 2));
    assert_eq!(grid.cell(0, 0), Some(Cell::Blank));
    write(&mut grid, "abc");
    assert_eq!(grid.cursor(), Cursor { row: 0, column: 2 });
    assert_eq!(grid.row_wrapped(0), Some(false));
    write(&mut grid, "d");
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('d')));
    assert_eq!(grid.row_wrapped(0), Some(true));
    Ok(())
}

#[test]
fn carriage_return_and_backspace_cancel_pending_wrap() -> Result<(), GridError> {
    let mut grid = Grid::new(3, 2, 0)?;
    write(&mut grid, "abc\x08X");
    assert_eq!(grid.cell(0, 1), Some(Cell::Single('X')));
    write(&mut grid, "Y\rZ");
    assert_eq!(grid.cell(0, 0), Some(Cell::Single('Z')));
    assert_eq!(grid.cell(0, 2), Some(Cell::Single('Y')));
    assert_eq!(grid.cursor(), Cursor { row: 0, column: 1 });
    assert_eq!(grid.row_wrapped(0), Some(false));
    Ok(())
}

#[test]
fn line_feed_keeps_the_column_and_tab_stops_at_the_margin() -> Result<(), GridError> {
    let mut grid = Grid::new(11, 2, 0)?;
    write(&mut grid, "a\t");
    assert_eq!(grid.cursor(), Cursor { row: 0, column: 8 });
    write(&mut grid, "\nz\t");
    assert_eq!(grid.cell(1, 8), Some(Cell::Single('z')));
    assert_eq!(grid.cursor(), Cursor { row: 1, column: 10 });
    Ok(())
}

#[test]
fn a_line_feed_at_the_right_margin_does_not_wrap_again() -> Result<(), GridError> {
    let mut grid = Grid::new(3, 2, 1)?;
    write(&mut grid, "abc\nX");
    assert_eq!(grid.cell(1, 2), Some(Cell::Single('X')));
    assert_eq!(grid.row_wrapped(0), Some(false));
    assert_eq!(grid.history_len(), 0);

    write(&mut grid, "\nY");
    assert_eq!(grid.history_len(), 1);
    assert_eq!(grid.history_cell(0, 0), Some(Cell::Single('a')));
    assert_eq!(grid.cell(0, 2), Some(Cell::Single('X')));
    assert_eq!(grid.cell(1, 2), Some(Cell::Single('Y')));
    Ok(())
}

#[test]
fn history_evicts_oldest_rows_and_clears_the_recycled_cells() -> Result<(), GridError> {
    let mut grid = Grid::new(3, 2, 2)?;
    write(&mut grid, "Aa\r\nBb\r\nCc\r\nDd\r\nE");
    assert_eq!(grid.history_len(), 2);
    assert_eq!(grid.history_cell(0, 0), Some(Cell::Single('B')));
    assert_eq!(grid.history_cell(1, 0), Some(Cell::Single('C')));
    assert_eq!(grid.cell(0, 0), Some(Cell::Single('D')));
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('E')));
    assert_eq!(grid.cell(1, 1), Some(Cell::Blank));
    assert_eq!(grid.history_cell(2, 0), None);
    assert_eq!(grid.cell(2, 0), None);
    assert_eq!(grid.cell(0, 3), None);
    Ok(())
}

#[test]
fn scrolling_retains_wrapped_flags_only_for_the_rows_that_move() -> Result<(), GridError> {
    let mut grid = Grid::new(2, 1, 1)?;
    write(&mut grid, "abc");
    assert_eq!(grid.history_cell(0, 1), Some(Cell::Single('b')));
    assert_eq!(grid.history_row_wrapped(0), Some(true));
    assert_eq!(grid.row_wrapped(0), Some(false));
    write(&mut grid, "\r\n");
    assert_eq!(grid.history_cell(0, 0), Some(Cell::Single('c')));
    assert_eq!(grid.history_row_wrapped(0), Some(false));
    assert_eq!(grid.cell(0, 0), Some(Cell::Blank));
    Ok(())
}

#[test]
fn the_model_distinguishes_soft_wrap_from_an_explicit_new_line() -> Result<(), GridError> {
    let mut soft = Grid::new(3, 2, 0)?;
    let mut hard = Grid::new(3, 2, 0)?;
    write(&mut soft, "abcD");
    write(&mut hard, "abc\r\nD");
    let soft: &dyn TerminalModel = &soft;
    let hard: &dyn TerminalModel = &hard;
    assert_eq!(soft.cursor(), hard.cursor());
    assert_eq!(soft.cell(1, 0), hard.cell(1, 0));
    assert_eq!(soft.row_wrapped(0), Some(true));
    assert_eq!(hard.row_wrapped(0), Some(false));
    Ok(())
}

#[test]
fn a_grid_without_history_still_scrolls() -> Result<(), GridError> {
    let mut grid = Grid::new(2, 1, 0)?;
    write(&mut grid, "ab\r\nc");
    assert_eq!(grid.history_len(), 0);
    assert_eq!(grid.history_cell(0, 0), None);
    assert_eq!(grid.cell(0, 0), Some(Cell::Single('c')));
    assert_eq!(grid.cell(0, 1), Some(Cell::Blank));
    Ok(())
}

#[test]
fn a_wide_character_wraps_before_writing_a_pair_that_would_not_fit() -> Result<(), GridError> {
    let mut grid = Grid::new(3, 2, 0)?;
    write(&mut grid, "ab界");
    assert_eq!(grid.cell(0, 2), Some(Cell::Blank));
    assert_eq!(grid.cell(1, 0), Some(Cell::Wide('界')));
    assert_eq!(grid.cell(1, 1), Some(Cell::Continuation));
    assert_eq!(grid.row_wrapped(0), Some(true));
    Ok(())
}

#[test]
fn overwriting_either_half_of_a_wide_character_clears_its_other_half() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 2, 0)?;
    write(&mut grid, "界\x08X");
    assert_eq!(grid.cell(0, 0), Some(Cell::Blank));
    assert_eq!(grid.cell(0, 1), Some(Cell::Single('X')));
    write(&mut grid, "\r界\rY");
    assert_eq!(grid.cell(0, 0), Some(Cell::Single('Y')));
    assert_eq!(grid.cell(0, 1), Some(Cell::Blank));
    Ok(())
}

#[test]
fn a_wide_character_in_one_column_does_not_create_a_spacer() -> Result<(), GridError> {
    let mut grid = Grid::new(1, 2, 0)?;
    write(&mut grid, "界a");
    assert_eq!(grid.cell(0, 0), Some(Cell::Single('界')));
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('a')));
    Ok(())
}

#[test]
fn zero_width_and_unsupported_control_characters_do_not_move_the_cursor() -> Result<(), GridError> {
    let mut grid = Grid::new(2, 1, 0)?;
    write(&mut grid, "A\u{0301}\x1b\u{009b}B");
    assert_eq!(grid.cell(0, 0), Some(Cell::Single('A')));
    assert_eq!(grid.cell(0, 1), Some(Cell::Single('B')));
    assert_eq!(grid.row_wrapped(0), Some(false));
    Ok(())
}

mod feed;
