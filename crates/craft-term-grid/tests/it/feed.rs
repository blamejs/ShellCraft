use craft_term_grid::{Cell, Cursor, Grid, GridError, TerminalFeed, TerminalModel};

#[test]
fn output_decoding_preserves_grid_content_at_every_split() -> Result<(), GridError> {
    let bytes = "a\x1b[31mé文\rb\nc".as_bytes();
    for split in 0..=bytes.len() {
        let mut grid = Grid::new(4, 2, 1)?;
        let mut feed = TerminalFeed::new();
        let (first, rest) = bytes.split_at(split);
        feed.advance(&mut grid, first);
        feed.advance(&mut grid, rest);
        assert_eq!(grid.cell(0, 0), Some(Cell::Single('b')), "split at {split}");
        assert_eq!(grid.cell(0, 1), Some(Cell::Single('é')), "split at {split}");
        assert_eq!(grid.cell(0, 2), Some(Cell::Wide('文')), "split at {split}");
        assert_eq!(grid.cell(0, 3), Some(Cell::Continuation), "split at {split}");
        assert_eq!(grid.cell(1, 1), Some(Cell::Single('c')), "split at {split}");
        assert_eq!(grid.cursor(), Cursor { row: 1, column: 2 }, "split at {split}");
    }
    Ok(())
}

#[test]
fn one_byte_reads_keep_editing_and_scrolling_in_order() -> Result<(), GridError> {
    let mut grid = Grid::new(12, 2, 1)?;
    let mut feed = TerminalFeed::new();
    for byte in b"\txy\x08z\r\nnext\r\nlast".chunks(1) {
        feed.advance(&mut grid, byte);
    }
    assert_eq!(grid.history_len(), 1);
    assert_eq!(grid.history_cell(0, 7), Some(Cell::Blank));
    assert_eq!(grid.history_cell(0, 8), Some(Cell::Single('x')));
    assert_eq!(grid.history_cell(0, 9), Some(Cell::Single('z')));
    assert_eq!(grid.cell(0, 0), Some(Cell::Single('n')));
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('l')));
    assert_eq!(grid.cursor(), Cursor { row: 1, column: 4 });
    Ok(())
}
