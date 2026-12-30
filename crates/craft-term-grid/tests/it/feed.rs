use craft_vt::rendition::{Color, Rendition, Underline};

use craft_term_grid::{Cell, Cursor, Grid, GridError, ReflowCursor, RenditionGrid, TerminalFeed, TerminalModel, TerminalQuery};

#[test]
fn soft_wrap_columns_distinguish_wide_padding_from_text_in_visible_rows_and_history() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 2, 2)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, "abc文abX".as_bytes());
    assert_eq!(grid.history_wrap_column(0), Some(3));
    assert_eq!(grid.history_cell(0, 3), Some(Cell::Blank));
    assert_eq!(grid.row_wrap_column(0), Some(4));
    assert_eq!(grid.row_wrap_column(1), None);

    let mut grid = Grid::new(4, 2, 0)?;
    feed.advance(&mut grid, "abc文".as_bytes());
    assert_eq!(grid.row_wrap_column(0), Some(3));
    feed.advance(&mut grid, b"\x1b[1;4Hd");
    assert_eq!(grid.row_wrap_column(0), Some(4));
    assert_eq!(grid.cell(0, 3), Some(Cell::Single('d')));

    let mut grid = Grid::new(4, 2, 0)?;
    feed.advance(&mut grid, "abcd\x1b[4G文".as_bytes());
    assert_eq!(grid.row_wrap_column(0), Some(4));
    assert_eq!(grid.cell(0, 3), Some(Cell::Single('d')));
    Ok(())
}

#[test]
fn wrapped_line_identity_survives_ring_eviction_and_history_clear() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 2, 2)?;
    let mut feed = TerminalFeed::new();
    let initial = grid.row_id(0).ok_or(GridError::Empty)?;
    feed.advance(&mut grid, b"abcdefghijklmnopqrstuvwxyz");
    assert_eq!(grid.history_len(), 2);
    assert_eq!(grid.history_cell(0, 0), Some(Cell::Single('m')));
    assert_eq!(grid.history_row_id(0), Some(initial));
    assert_eq!(grid.history_row_id(1), Some(initial));
    assert_eq!(grid.row_id(1), Some(initial));

    feed.advance(&mut grid, b"\x1b[3J");
    assert_eq!(grid.history_row_id(0), None);
    assert_eq!(grid.row_id(0), Some(initial));
    feed.advance(&mut grid, b"\r\nx");
    assert_eq!(grid.row_id(0), Some(initial));
    assert_ne!(grid.row_id(1), Some(initial));
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('x')));

    let mut grid = Grid::new(4, 2, 0)?;
    let second = grid.row_id(1).ok_or(GridError::Empty)?;
    feed.advance(&mut grid, b"abcdx");
    assert_eq!(grid.row_id(1), grid.row_id(0));
    feed.advance(&mut grid, b"\x1b[1;4H\x1b[K");
    assert_eq!(grid.row_id(1), Some(second));
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('x')));
    Ok(())
}

#[test]
fn erasing_the_display_separates_new_output_from_wrapped_history() -> Result<(), GridError> {
    for clear in [b"\x1b[H\x1b[J".as_slice(), b"\x1b[2;4H\x1b[1J", b"\x1b[2J"] {
        let mut grid = Grid::new(4, 2, 2)?;
        let mut feed = TerminalFeed::new();
        feed.advance(&mut grid, b"abcdefghi");
        assert_eq!(grid.history_wrap_column(0), Some(4));
        assert_eq!(grid.row_id(0), grid.history_row_id(0));

        feed.advance(&mut grid, b"\x1b[?47h");
        feed.advance(&mut grid, clear);
        feed.advance(&mut grid, b"\x1b[?47l");
        assert_eq!(grid.history_wrap_column(0), Some(4));
        assert_eq!(grid.row_id(0), grid.history_row_id(0));
        assert_eq!(grid.cell(0, 0), Some(Cell::Single('e')));

        feed.advance(&mut grid, clear);
        feed.advance(&mut grid, b"\x1b[HX");
        let mut history = [Cell::Blank; 8];
        let line = grid.reflow_line(0, 8)?.ok_or(GridError::Empty)?;
        assert!(line.copy_row(0, &mut history));
        assert_eq!(&history[..4], &[Cell::Single('a'), Cell::Single('b'), Cell::Single('c'), Cell::Single('d')]);
        assert_eq!(&history[4..], &[Cell::Blank; 4], "{clear:?}");
        assert_eq!(grid.history_len(), 1);
        assert_ne!(grid.row_id(0), grid.history_row_id(0));
        assert_eq!(grid.cell(0, 0), Some(Cell::Single('X')));
    }
    Ok(())
}

#[test]
fn partially_erasing_the_display_keeps_a_surviving_visible_continuation() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 2, 2)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"abcdefghi");
    feed.advance(&mut grid, b"\x1b[1;2H\x1b[JX");
    assert_eq!(grid.row_id(0), grid.history_row_id(0));
    let mut history = [Cell::Blank; 8];
    let line = grid.reflow_line(0, 8)?.ok_or(GridError::Empty)?;
    assert!(line.copy_row(0, &mut history));
    assert_eq!(
        history,
        [Cell::Single('a'), Cell::Single('b'), Cell::Single('c'), Cell::Single('d'), Cell::Single('e'), Cell::Single('X'), Cell::Blank, Cell::Blank]
    );
    Ok(())
}

#[test]
fn reflow_retains_wide_text_and_the_same_cursor_across_repeated_width_changes() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 4, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, "abc文def".as_bytes());
    let id = grid.row_id(0).ok_or(GridError::Empty)?;
    let mut line = grid.reflow_line(1, 1)?.ok_or(GridError::Empty)?;
    assert_eq!(line.id(), id);
    assert_eq!(line.row_count(), 8);
    let mut narrow = [Cell::Blank];
    assert!(line.copy_row(3, &mut narrow));
    assert_eq!(narrow, [Cell::Single('文')]);
    assert_eq!(line.cursor(), Some(ReflowCursor { position: Cursor { row: 7, column: 0 }, pending_wrap: false }));

    for width in [8, 2, 1, 4, 3, 1, 4] {
        line.set_columns(width)?;
        assert_eq!(line.id(), id);
    }
    assert_eq!(line.row_count(), 3);
    assert_eq!(line.wrap_column(0), Some(3));
    let mut row = [Cell::Blank; 4];
    assert!(line.copy_row(1, &mut row));
    assert_eq!(row, [Cell::Wide('文'), Cell::Continuation, Cell::Single('d'), Cell::Single('e')]);
    assert!(line.copy_row(2, &mut row));
    assert_eq!(row, [Cell::Single('f'), Cell::Blank, Cell::Blank, Cell::Blank]);
    let cursor = Some(ReflowCursor { position: Cursor { row: 2, column: 1 }, pending_wrap: false });
    assert_eq!(line.cursor(), cursor);
    assert_eq!(line.set_columns(0), Err(GridError::Empty));
    assert_eq!(line.cursor(), cursor);
    Ok(())
}

#[test]
fn reflow_retains_wide_trail_and_pending_wrap_cursor_anchors() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 2, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, "文x\x1b[2G".as_bytes());
    let mut line = grid.reflow_line(0, 1)?.ok_or(GridError::Empty)?;
    assert_eq!(line.cursor(), Some(ReflowCursor { position: Cursor::default(), pending_wrap: false }));
    line.set_columns(4)?;
    assert_eq!(line.cursor(), Some(ReflowCursor { position: Cursor { row: 0, column: 1 }, pending_wrap: false }));

    let mut grid = Grid::new(4, 2, 0)?;
    feed.advance(&mut grid, b"abcd");
    let mut line = grid.reflow_line(0, 2)?.ok_or(GridError::Empty)?;
    assert_eq!(line.cursor(), Some(ReflowCursor { position: Cursor { row: 1, column: 1 }, pending_wrap: true }));
    line.set_columns(4)?;
    assert_eq!(line.cursor(), Some(ReflowCursor { position: Cursor { row: 0, column: 3 }, pending_wrap: true }));
    Ok(())
}

#[test]
fn reflowed_viewport_retains_rows_below_the_cursor_when_the_view_shrinks() -> Result<(), GridError> {
    let mut grid = Grid::new(5, 4, 2)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"one\r\ntwo\r\nthree\r\nfour\x1b[2;2H");
    let cursor_line = grid.row_id(1).ok_or(GridError::Empty)?;
    let below = grid.row_id(2).ok_or(GridError::Empty)?;
    let mut viewport = grid.reflow_viewport(3, 1)?;
    assert_eq!(viewport.visible_rows(), 1..2);
    assert_eq!(viewport.stored_rows(), 6);
    assert_eq!(viewport.stored_row_id(1), Some(cursor_line));
    assert_eq!(viewport.stored_row_id(2), Some(below));
    assert_eq!(viewport.stored_row_id(3), Some(below));
    assert_eq!(viewport.cursor(), Some(ReflowCursor { position: Cursor { row: 0, column: 1 }, pending_wrap: false }));
    let mut narrow = [Cell::Blank; 3];
    assert!(viewport.copy_stored_row(2, &mut narrow));
    assert_eq!(narrow, [Cell::Single('t'), Cell::Single('h'), Cell::Single('r')]);

    viewport.set_size(3, 3)?;
    assert_eq!(viewport.visible_rows(), 0..3);
    assert_eq!(viewport.cursor(), Some(ReflowCursor { position: Cursor { row: 1, column: 1 }, pending_wrap: false }));
    viewport.set_size(3, 1)?;
    assert_eq!(viewport.visible_rows(), 1..2);
    assert_eq!(viewport.stored_row_id(1), Some(cursor_line));
    assert_eq!(viewport.cursor(), Some(ReflowCursor { position: Cursor { row: 0, column: 1 }, pending_wrap: false }));

    viewport.set_size(1, 2)?;
    viewport.set_size(5, 4)?;
    assert_eq!(viewport.visible_rows(), 0..4);
    assert_eq!(viewport.stored_row_id(2), Some(below));
    assert_eq!(viewport.cursor(), Some(ReflowCursor { position: Cursor { row: 1, column: 1 }, pending_wrap: false }));
    let mut wide = [Cell::Blank; 5];
    assert!(viewport.copy_stored_row(2, &mut wide));
    assert_eq!(wide, [Cell::Single('t'), Cell::Single('h'), Cell::Single('r'), Cell::Single('e'), Cell::Single('e')]);
    assert_eq!(viewport.set_size(usize::MAX, 4), Err(GridError::TooLarge));
    assert_eq!(viewport.visible_rows(), 0..4);
    assert_eq!(grid.cursor(), Cursor { row: 1, column: 1 });
    Ok(())
}

#[test]
fn resizing_a_grid_restores_rows_below_the_cursor_and_keeps_history_identity() -> Result<(), GridError> {
    let mut grid = Grid::new(5, 4, 2)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"one\r\ntwo\r\nthree\r\nfour\x1b[2;2H");
    let above = grid.row_id(0).ok_or(GridError::Empty)?;
    let below = grid.row_id(2).ok_or(GridError::Empty)?;
    assert!(matches!(grid.resized(0, 4), Err(GridError::Empty)));
    let narrow = grid.resized(3, 1)?;
    assert_eq!(grid.cursor(), Cursor { row: 1, column: 1 });
    assert_eq!(narrow.cursor(), Cursor { row: 0, column: 1 });
    assert_eq!(narrow.history_row_id(0), Some(above));
    assert_eq!(row_cells(&narrow, 0), [Cell::Single('t'), Cell::Single('w'), Cell::Single('o')]);

    let restored = narrow.resized(5, 4)?;
    assert_eq!(restored.cursor(), grid.cursor());
    assert_eq!(restored.row_id(2), Some(below));
    for row in 0..grid.rows() {
        assert_eq!(row_cells(&restored, row), row_cells(&grid, row));
    }
    assert_eq!(restored.changed_rows().count(), 4);
    Ok(())
}

#[test]
fn resizing_preserves_both_screen_buffers_and_the_saved_primary_cursor() -> Result<(), GridError> {
    let mut grid = Grid::new(5, 3, 2)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, "abc文\r\nnext\x1b[?1049h\x1b[Halt文Z".as_bytes());
    let narrow = grid.resized(1, 2)?;
    assert_eq!(narrow.history_len(), 0);
    let mut grid = narrow.resized(5, 3)?;
    assert_eq!(row_cells(&grid, 0), [Cell::Single('a'), Cell::Single('l'), Cell::Single('t'), Cell::Wide('文'), Cell::Continuation]);
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('Z')));
    feed.advance(&mut grid, b"\x1b[?1049l");
    assert_eq!(row_cells(&grid, 0), [Cell::Single('a'), Cell::Single('b'), Cell::Single('c'), Cell::Wide('文'), Cell::Continuation]);
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('n')));
    assert_eq!(grid.cursor(), Cursor { row: 1, column: 4 });
    Ok(())
}

#[test]
fn resizing_retains_saved_cursors_on_both_sides_of_the_viewport() -> Result<(), GridError> {
    for (saved_row, active_row, setup) in [(0, 2, b"\x1b[1;3H\x1b7\x1b[3;2H"), (2, 0, b"\x1b[3;3H\x1b7\x1b[1;2H")] {
        let mut grid = Grid::new(4, 3, 2)?;
        let mut feed = TerminalFeed::new();
        feed.advance(&mut grid, b"one\r\ntwo\r\nend");
        feed.advance(&mut grid, setup);
        assert_eq!(grid.cursor().row, active_row);

        let mut narrow = grid.resized(4, 1)?;
        feed.advance(&mut narrow, b"\x1b8");
        assert_eq!(narrow.cursor(), Cursor { row: 0, column: 2 });

        let mut restored = narrow.resized(4, 3)?;
        feed.advance(&mut restored, b"\x1b8");
        assert_eq!(restored.cursor(), Cursor { row: saved_row, column: 2 });
    }
    Ok(())
}

#[test]
fn resizing_preserves_a_saved_cursor_past_the_last_glyph_of_its_line() -> Result<(), GridError> {
    let mut grid = Grid::new(5, 3, 2)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"abc\x1b7\r\nXX\r\nZZ");
    let narrow = grid.resized(3, 1)?;
    let mut restored = narrow.resized(5, 3)?;
    feed.advance(&mut restored, b"\x1b8");
    assert_eq!(restored.cursor(), Cursor { row: 0, column: 3 });
    Ok(())
}

#[test]
fn an_evicted_saved_position_does_not_rearm_wrap_after_another_resize() -> Result<(), GridError> {
    let mut grid = Grid::new(2, 2, 1)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"ab\x1b7cd");
    let mut short = grid.resized(2, 1)?;
    feed.advance(&mut short, b"\x1b[3J");
    let mut narrow = short.resized(1, 2)?;
    feed.advance(&mut narrow, b"\x1b8");
    assert_eq!(narrow.cursor(), Cursor { row: 1, column: 0 });
    feed.advance(&mut narrow, b"X");
    assert_eq!(narrow.cell(0, 0), Some(Cell::Single('c')));
    assert_eq!(narrow.cell(1, 0), Some(Cell::Single('X')));
    Ok(())
}

#[test]
fn resizing_preserves_the_cursor_in_padding_before_a_wrapped_wide_glyph() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 3, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, "abc文\x1b[1;4H".as_bytes());
    let resized = grid.resized(4, 3)?;
    assert_eq!(resized.cursor(), Cursor { row: 0, column: 3 });
    let wide = resized.resized(6, 3)?;
    let mut restored = wide.resized(4, 3)?;
    assert_eq!(restored.cursor(), Cursor { row: 0, column: 3 });
    feed.advance(&mut restored, b"X");
    assert_eq!(restored.cell(0, 3), Some(Cell::Single('X')));
    assert_eq!(restored.cell(1, 0), Some(Cell::Wide('文')));
    Ok(())
}

#[test]
fn resizing_preserves_saved_pending_wrap_after_the_line_gains_wide_padding() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 3, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, "abcd\x1b7\r\x1b[Kabc文".as_bytes());
    let mut resized = grid.resized(4, 3)?;

    feed.advance(&mut grid, b"\x1b8Z");
    feed.advance(&mut resized, b"\x1b8Z");
    assert_eq!(grid.cursor(), Cursor { row: 1, column: 1 });
    assert_eq!(resized.cursor(), grid.cursor());
    assert_eq!(resized.cell(1, 0), Some(Cell::Single('Z')));
    let wide = resized.resized(6, 3)?;
    assert_eq!(wide.cell(0, 3), Some(Cell::Single('Z')));
    assert_eq!(wide.cell(0, 4), Some(Cell::Blank));
    Ok(())
}

#[test]
fn deferred_wrap_caret_returns_to_the_margin_after_a_wider_resize() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 3, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"abcd\x1b7");
    let mut wide = grid.resized(6, 3)?;
    assert_eq!(wide.cursor(), Cursor { row: 0, column: 4 });
    feed.advance(&mut wide, b"\x1b[2;2H\x1b8");
    assert_eq!(wide.cursor(), Cursor { row: 0, column: 4 });

    let mut restored = wide.resized(4, 3)?;
    assert_eq!(restored.cursor(), Cursor { row: 0, column: 3 });
    assert_eq!(restored.row_wrapped(0), Some(false));
    let mut after_backspace = wide.resized(4, 3)?;
    feed.advance(&mut after_backspace, b"\x08");
    assert_eq!(after_backspace.cursor(), Cursor { row: 0, column: 2 });
    feed.advance(&mut restored, b"X");
    assert_eq!(restored.cell(0, 3), Some(Cell::Single('d')));
    assert_eq!(restored.cell(1, 0), Some(Cell::Single('X')));

    feed.advance(&mut wide, b"\x1b[1;5H");
    let explicitly_positioned = wide.reflow_line(0, 4)?.ok_or(GridError::Empty)?;
    assert_eq!(explicitly_positioned.cursor(), Some(ReflowCursor { position: Cursor { row: 1, column: 0 }, pending_wrap: false }));
    Ok(())
}

#[test]
fn resize_keeps_a_saved_caret_on_a_new_wide_trailing_cell() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 3, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"abcd\x1b7");
    let mut widened = grid.resized(6, 3)?;
    feed.advance(&mut widened, "\x1b[1;4H文\x1b[1;1H".as_bytes());

    let mut narrow = widened.resized(4, 3)?;
    assert_eq!(narrow.cell(1, 0), Some(Cell::Wide('文')));
    assert_eq!(narrow.cell(1, 1), Some(Cell::Continuation));
    feed.advance(&mut narrow, b"\x1b8");
    assert_eq!(narrow.cursor(), Cursor { row: 1, column: 1 });
    feed.advance(&mut narrow, b"X");
    assert_eq!(narrow.cell(1, 0), Some(Cell::Blank));
    assert_eq!(narrow.cell(1, 1), Some(Cell::Single('X')));
    Ok(())
}

#[test]
fn reflow_line_indexes_only_exposed_alternate_rows() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 3, 2)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"\x1b[?1049haa\r\nbb\r\ncc");
    let narrow = grid.resized(4, 1)?;
    assert_eq!(narrow.history_len(), 0);
    let line = narrow.reflow_line(0, 4)?.ok_or(GridError::Empty)?;
    let mut cells = [Cell::Blank; 4];
    assert!(line.copy_row(0, &mut cells));
    assert_eq!(cells[0], Cell::Single('c'));
    assert!(narrow.reflow_line(1, 4)?.is_none());

    let mut wrapped = Grid::new(4, 3, 2)?;
    feed.advance(&mut wrapped, b"\x1b[?1049habcdefghijk");
    let narrow = wrapped.resized(4, 1)?;
    let line = narrow.reflow_line(0, 12)?.ok_or(GridError::Empty)?;
    assert_eq!(Some(line.id()), narrow.row_id(0));
    let mut cells = [Cell::Blank; 12];
    assert!(line.copy_row(0, &mut cells));
    assert_eq!(cells[0], Cell::Single('a'));
    assert_eq!(cells[10], Cell::Single('k'));
    Ok(())
}

#[test]
fn alternate_screen_row_identity_includes_its_retained_line_head() -> Result<(), GridError> {
    let mut grid = Grid::new(3, 2, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"\x1b[?1049habcdef");
    let id = grid.row_id(0).ok_or(GridError::Empty)?;
    assert_eq!(grid.row_id(1), Some(id));

    let mut narrow = grid.resized(1, 1)?;
    assert_eq!(narrow.cell(0, 0), Some(Cell::Single('f')));
    assert_eq!(narrow.row_id(0), Some(id));
    let restored = narrow.resized(3, 2)?;
    assert_eq!(restored.row_id(restored.cursor().row), Some(id));

    feed.advance(&mut narrow, b"g");
    assert_eq!(narrow.cell(0, 0), Some(Cell::Single('g')));
    assert_eq!(narrow.row_id(0), Some(id));
    Ok(())
}

#[test]
fn resizing_through_one_column_restores_a_cursor_on_a_wide_trail() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 2, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, "文x\x1b[2G\x1b7".as_bytes());
    let mut narrow = grid.resized(1, 2)?;
    assert_eq!(narrow.cursor(), Cursor::default());
    let restored = narrow.resized(4, 2)?;
    assert_eq!(restored.cursor(), Cursor { row: 0, column: 1 });
    assert_eq!(restored.cell(0, 1), Some(Cell::Continuation));

    feed.advance(&mut narrow, b"\r");
    let mut restored = narrow.resized(4, 2)?;
    assert_eq!(restored.cursor(), Cursor::default());
    feed.advance(&mut restored, b"\x1b8");
    assert_eq!(restored.cursor(), Cursor { row: 0, column: 1 });

    feed.advance(&mut grid, b"\x1b[?7l");
    let mut narrow = grid.resized(1, 2)?;
    feed.advance(&mut narrow, "界".as_bytes());
    let restored = narrow.resized(4, 2)?;
    assert_eq!(restored.cursor(), Cursor::default());
    assert_eq!(restored.cell(0, 0), Some(Cell::Wide('界')));
    Ok(())
}

#[test]
fn disabling_autowrap_cancels_pending_wrap_and_overwrites_the_margin() -> Result<(), GridError> {
    let bytes = b"1234\x1b[?7lXY\x1b[?7hZ!";
    for split in 0..=bytes.len() {
        let mut grid = Grid::new(4, 2, 1)?;
        let mut feed = TerminalFeed::new();
        let (first, rest) = bytes.split_at(split);
        feed.advance(&mut grid, first);
        feed.advance(&mut grid, rest);
        assert_eq!(row_cells(&grid, 0), [Cell::Single('1'), Cell::Single('2'), Cell::Single('3'), Cell::Single('Z')], "split at {split}");
        assert_eq!(grid.cell(1, 0), Some(Cell::Single('!')));
        assert_eq!(grid.row_wrapped(0), Some(true));
        assert_eq!(grid.cursor(), Cursor { row: 1, column: 1 });
    }
    Ok(())
}

#[test]
fn a_wide_character_at_the_right_edge_does_not_split_or_wrap_when_disabled() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 2, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, "\x1b[?7labc文".as_bytes());
    assert_eq!(grid.cursor(), Cursor { row: 0, column: 3 });
    assert_eq!(grid.cell(0, 2), Some(Cell::Single('c')));
    assert_eq!(grid.cell(0, 3), Some(Cell::Blank));
    assert_eq!(grid.row_wrapped(0), Some(false));
    feed.advance(&mut grid, "\x1b[3G文".as_bytes());
    assert_eq!(grid.cell(0, 2), Some(Cell::Wide('文')));
    assert_eq!(grid.cell(0, 3), Some(Cell::Continuation));
    feed.advance(&mut grid, b"X");
    assert_eq!(grid.cell(0, 2), Some(Cell::Blank));
    assert_eq!(grid.cell(0, 3), Some(Cell::Single('X')));
    assert_eq!(grid.cursor(), Cursor { row: 0, column: 3 });
    Ok(())
}

#[test]
fn restoring_the_cursor_restores_autowrap_and_the_deferred_wrap() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 2, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"1234\x1b7\x1b[?7lD\x1b8Y");
    assert_eq!(grid.cell(0, 3), Some(Cell::Single('D')));
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('Y')));
    assert_eq!(grid.row_wrapped(0), Some(true));
    feed.advance(&mut grid, b"\x1b[2;4H\x1b[?7l\x1b[?1048h\x1b[?7h\x1b[?1048lABC");
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('Y')));
    assert_eq!(grid.cell(1, 3), Some(Cell::Single('C')));
    assert_eq!(grid.row_wrapped(1), Some(false));
    assert_eq!(grid.cursor(), Cursor { row: 1, column: 3 });
    Ok(())
}

#[test]
fn resizing_preserves_active_and_saved_autowrap_modes() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 3, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"\x1b[?7labc\x1b[3G\x1b7");
    let mut grid = grid.resized(3, 3)?;

    let row = grid.cursor().row;
    assert_eq!(grid.cursor(), Cursor { row, column: 2 });
    feed.advance(&mut grid, b"X");
    assert_eq!(grid.cell(row, 2), Some(Cell::Single('X')));
    assert_eq!(grid.row_wrapped(row), Some(false));
    feed.advance(&mut grid, b"\x1b[3GY");
    assert_eq!(grid.cell(row, 2), Some(Cell::Single('Y')));
    assert_eq!(grid.row_wrapped(row), Some(false));
    assert_eq!(grid.cursor(), Cursor { row, column: 2 });

    feed.advance(&mut grid, b"\x1b[?7h\x1b8\x1b[3GUV");
    assert_eq!(grid.cell(row, 2), Some(Cell::Single('V')));
    assert_eq!(grid.row_wrapped(row), Some(false));
    assert_eq!(grid.cursor(), Cursor { row, column: 2 });
    Ok(())
}

#[test]
fn programmable_tab_stops_move_across_words_in_both_directions() -> Result<(), GridError> {
    let mut grid = Grid::new(140, 2, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"\x1b[3g\x1b[6G\x1bH\x1b[65G\x1bH\x1b[129G\x1bH\r");
    grid.clear_row_damage();
    feed.advance(&mut grid, b"\t");
    assert_eq!(grid.cursor().column, 5);
    feed.advance(&mut grid, b"\x1b[2I");
    assert_eq!(grid.cursor().column, 128);
    feed.advance(&mut grid, b"\x1b[2Z");
    assert_eq!(grid.cursor().column, 5);
    feed.advance(&mut grid, b"\x1b[g\r\t");
    assert_eq!(grid.cursor().column, 64);
    feed.advance(&mut grid, b"\x1b[65535I");
    assert_eq!(grid.cursor(), Cursor { row: 0, column: 139 });
    feed.advance(&mut grid, b"\x1b[65535Z");
    assert_eq!(grid.cursor(), Cursor::default());
    assert_eq!(grid.changed_rows().count(), 0);
    Ok(())
}

#[test]
fn tab_reset_restores_defaults_and_ignores_unrelated_parameters() -> Result<(), GridError> {
    let mut grid = Grid::new(17, 2, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"\x1b[3g\x1b[?5;1W\t");
    assert_eq!(grid.cursor().column, 16);
    feed.advance(&mut grid, b"\r\x1b[?5W\x1b[0I");
    assert_eq!(grid.cursor().column, 8);
    feed.advance(&mut grid, b"\x1b[1g\r\t");
    assert_eq!(grid.cursor().column, 8);
    feed.advance(&mut grid, b"\x1b[9G\x1b[g\r\t");
    assert_eq!(grid.cursor().column, 16);
    feed.advance(&mut grid, b"\x1b[?5W\x1b[Z");
    assert_eq!(grid.cursor().column, 8);
    let mut narrow = Grid::new(1, 1, 0)?;
    feed.advance(&mut narrow, b"\x1b[3g\t\x1b[65535Z\x1b[65535I");
    assert_eq!(narrow.cursor(), Cursor::default());
    Ok(())
}

#[test]
fn clearing_all_tab_stops_applies_to_columns_exposed_by_resize() -> Result<(), GridError> {
    let mut grid = Grid::new(8, 2, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"\x1b[3g\x1b[6G\x1bH\r");
    let mut wide = grid.resized(66, 2)?;
    feed.advance(&mut wide, b"\t");
    assert_eq!(wide.cursor().column, 5);
    feed.advance(&mut wide, b"\t");
    assert_eq!(wide.cursor().column, wide.columns() - 1);

    feed.advance(&mut wide, b"\x1b[?5W\x1b[65G");
    let mut wider = wide.resized(140, 2)?;
    feed.advance(&mut wider, b"\x1b[8I");
    assert_eq!(wider.cursor().column, 128);
    Ok(())
}

#[test]
fn character_edits_handle_wide_cell_cuts_and_keep_the_cursor() -> Result<(), GridError> {
    let mut grid = Grid::new(8, 2, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, "ab文cd語\r\na文bc語Z\x1b[1;4H".as_bytes());
    grid.clear_row_damage();
    feed.advance(&mut grid, b"\x1b[@");
    assert_eq!(grid.changed_rows().collect::<Vec<_>>(), [0]);
    assert_eq!(grid.cursor(), Cursor { row: 0, column: 3 });
    assert_eq!(
        row_cells(&grid, 0),
        [Cell::Single('a'), Cell::Single('b'), Cell::Blank, Cell::Blank, Cell::Blank, Cell::Single('c'), Cell::Single('d'), Cell::Blank]
    );

    feed.advance(&mut grid, b"\x1b[2;2H\x1b[0P");
    assert_eq!(
        row_cells(&grid, 1),
        [Cell::Single('a'), Cell::Blank, Cell::Single('b'), Cell::Single('c'), Cell::Wide('語'), Cell::Continuation, Cell::Single('Z'), Cell::Blank]
    );
    feed.advance(&mut grid, b"\x1b[2;6H\x1b[X");
    assert_eq!(grid.cursor(), Cursor { row: 1, column: 5 });
    assert_eq!(&row_cells(&grid, 1)[3..7], [Cell::Single('c'), Cell::Blank, Cell::Blank, Cell::Single('Z')]);
    feed.advance(&mut grid, b"\x1b[65535P");
    assert_eq!(&row_cells(&grid, 1)[4..], [Cell::Blank; 4]);
    Ok(())
}

#[test]
fn line_edits_and_explicit_scroll_keep_rows_outside_wrapped_margins() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 6, 3)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"a\r\nb\r\nc\r\nd\r\ne\r\nf\r\ng\r\nh\r\ni\r\nj\r\nk\r\nl\x1b[2;5r\x1b[6;2H");
    grid.clear_row_damage();
    feed.advance(&mut grid, b"\x1b[9L\x1b[1;2;3;4;5T");
    assert_eq!(grid.cursor(), Cursor { row: 5, column: 1 });
    assert_eq!(grid.changed_rows().count(), 0);
    feed.advance(&mut grid, b"\x1b[2S");
    let first_cells = |grid: &Grid| (0..6).filter_map(|row| grid.cell(row, 0)).collect::<Vec<_>>();
    assert_eq!(first_cells(&grid), [Cell::Single('g'), Cell::Single('j'), Cell::Single('k'), Cell::Blank, Cell::Blank, Cell::Single('l')]);
    assert_eq!(grid.changed_rows().collect::<Vec<_>>(), [1, 2, 3, 4]);
    feed.advance(&mut grid, b"\x1b[2^\x1b[4;3H\x1b[L");
    assert_eq!(first_cells(&grid), [Cell::Single('g'), Cell::Blank, Cell::Blank, Cell::Blank, Cell::Single('j'), Cell::Single('l')]);
    assert_eq!(grid.cursor(), Cursor { row: 3, column: 0 });
    feed.advance(&mut grid, b"\x1b[M");
    assert_eq!(first_cells(&grid), [Cell::Single('g'), Cell::Blank, Cell::Blank, Cell::Single('j'), Cell::Blank, Cell::Single('l')]);
    assert_eq!(grid.history_cell(2, 0), Some(Cell::Single('f')));
    feed.advance(&mut grid, b"\x1b[65535T");
    assert_eq!(first_cells(&grid), [Cell::Single('g'), Cell::Blank, Cell::Blank, Cell::Blank, Cell::Blank, Cell::Single('l')]);
    Ok(())
}

#[test]
fn explicit_full_screen_scroll_up_retains_primary_history() -> Result<(), GridError> {
    let mut grid = Grid::new(3, 2, 2)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"A\r\nB\x1b[65535S");
    assert_eq!(grid.cursor(), Cursor { row: 1, column: 1 });
    assert_eq!(grid.history_len(), 2);
    assert_eq!(grid.history_cell(0, 0), Some(Cell::Single('A')));
    assert_eq!(grid.history_cell(1, 0), Some(Cell::Single('B')));
    assert_eq!(grid.cell(0, 0), Some(Cell::Blank));
    assert_eq!(grid.cell(1, 0), Some(Cell::Blank));
    Ok(())
}

#[test]
fn counted_full_screen_scroll_matches_repeated_single_scrolls() -> Result<(), GridError> {
    for history in [0, 3, 20] {
        for text in [b"a\r\nb\r\nc\r\nd\r\ne\r\nf\r\ng".as_slice(), b"aaaaabbbbbcccccdddddeeeeefffff"] {
            for resized in [false, true] {
                let mut counted = Grid::new(5, 4, history)?;
                let mut single = Grid::new(5, 4, history)?;
                let mut counted_feed = TerminalFeed::new();
                let mut single_feed = TerminalFeed::new();
                for (grid, feed) in [(&mut counted, &mut counted_feed), (&mut single, &mut single_feed)] {
                    feed.advance(grid, text);
                    feed.advance(grid, b"\x1b7");
                    if resized {
                        *grid = grid.resized(4, 3)?;
                    }
                    grid.clear_row_damage();
                }
                counted_feed.advance(&mut counted, b"\x1b[3S");
                single_feed.advance(&mut single, b"\x1b[S\x1b[S\x1b[S");

                assert_eq!(counted.cursor(), single.cursor());
                assert_eq!(counted.changed_rows().collect::<Vec<_>>(), (0..counted.rows()).collect::<Vec<_>>());
                assert_eq!(counted.history_len(), single.history_len());
                for row in 0..counted.history_len() {
                    assert_eq!(counted.history_row_id(row), single.history_row_id(row));
                    assert_eq!(counted.history_row_wrapped(row), single.history_row_wrapped(row));
                    for column in 0..counted.columns() {
                        assert_eq!(counted.history_cell(row, column), single.history_cell(row, column));
                    }
                }
                for row in 0..counted.rows() {
                    assert_eq!(counted.row_id(row), single.row_id(row));
                    assert_eq!(counted.row_wrapped(row), single.row_wrapped(row));
                    assert_eq!(row_cells(&counted, row), row_cells(&single, row));
                }
                counted_feed.advance(&mut counted, b"\x1b8");
                single_feed.advance(&mut single, b"\x1b8");
                assert_eq!(counted.cursor(), single.cursor());
            }
        }
    }
    Ok(())
}

fn row_cells(grid: &Grid, row: usize) -> Vec<Cell> {
    (0..grid.columns()).filter_map(|column| grid.cell(row, column)).collect()
}

#[test]
fn fullscreen_program_returns_to_the_shell_cursor_and_output() -> Result<(), GridError> {
    let bytes = b"old\r\nmain\r\ntail\x1b[2;3H\x1b[?1049h\x1b[HALT\r\nX\r\nY\x1b[?1049l";
    for split in 0..=bytes.len() {
        let mut grid = Grid::new(6, 2, 2)?;
        let mut feed = TerminalFeed::new();
        let (first, rest) = bytes.split_at(split);
        feed.advance(&mut grid, first);
        feed.advance(&mut grid, rest);
        assert_eq!(grid.cursor(), Cursor { row: 1, column: 2 }, "split at {split}");
        assert_eq!(grid.cell(0, 0), Some(Cell::Single('m')), "split at {split}");
        assert_eq!(grid.cell(1, 0), Some(Cell::Single('t')), "split at {split}");
        assert_eq!(grid.history_len(), 1);
        assert_eq!(grid.history_cell(0, 0), Some(Cell::Single('o')));
        grid.clear_row_damage();
        feed.advance(&mut grid, b"\x1b[?47h");
        assert_eq!(grid.changed_rows().collect::<Vec<_>>(), [0, 1]);
        assert_eq!(grid.history_len(), 0);
        assert_eq!(grid.cell(0, 0), Some(Cell::Single('X')));
        assert_eq!(grid.cursor(), Cursor { row: 1, column: 2 });
        feed.advance(&mut grid, b"\x1b[?1047l\x1b[?47h");
        assert_eq!(grid.cell(0, 0), Some(Cell::Blank));
    }
    Ok(())
}

#[test]
fn a_primary_hard_reset_saves_displayed_rows_with_the_normal_history_limit() -> Result<(), GridError> {
    for capacity in [0, 2, 4] {
        let mut grid = RenditionGrid::new(4, 3, capacity)?;
        let mut feed = TerminalFeed::new();
        feed.advance(&mut grid, b"\x1b[31maaaa\r\n\x1b[42mbbbbccccdddd");
        assert_eq!(grid.history_len(), capacity.min(1));
        let ids = [grid.history_row_id(0), grid.row_id(0), grid.row_id(1), grid.row_id(2)];

        feed.advance(&mut grid, b"\x1bc");

        assert_eq!(grid.cursor(), Cursor::default());
        assert_eq!(grid.history_len(), capacity);
        let old_rows = *b"abcd";
        let oldest = old_rows.len() - capacity;
        for (offset, &glyph) in old_rows[oldest..].iter().enumerate() {
            let background = if glyph == b'a' { Color::Default } else { Color::Indexed(2) };
            for column in 0..4 {
                assert_eq!(grid.history_cell(offset, column), Some(Cell::Single(char::from(glyph))));
                assert_eq!(
                    grid.history_rendition(offset, column),
                    Some(Rendition { foreground: Color::Indexed(1), background, ..Rendition::default() })
                );
            }
            assert_eq!(grid.history_row_id(offset), ids[oldest + offset]);
            assert_eq!(grid.history_row_wrapped(offset), Some(matches!(glyph, b'b' | b'c')));
        }
        for row in 0..3 {
            assert_eq!(grid.cell(row, 0), Some(Cell::Blank));
            assert_eq!(grid.cell_rendition(row, 0), Some(Rendition::default()));
        }
    }
    Ok(())
}

#[test]
fn hard_reset_separates_the_last_saved_row_from_the_clean_viewport() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 4, 4)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"abcdefghijkl\x1b[H");
    let mut narrowed = grid.resized(4, 1)?;
    let old_line = narrowed.row_id(0);
    assert_eq!(narrowed.history_len(), 0);
    assert_eq!(narrowed.row_wrapped(0), Some(true));

    feed.advance(&mut narrowed, b"\x1bcZ");

    assert_eq!(narrowed.history_len(), 1);
    assert_eq!(narrowed.history_row_id(0), old_line);
    assert_eq!(narrowed.history_cell(0, 3), Some(Cell::Single('d')));
    assert_eq!(narrowed.history_row_wrapped(0), Some(false));
    assert_eq!(narrowed.cell(0, 0), Some(Cell::Single('Z')));
    assert_ne!(narrowed.row_id(0), old_line);
    Ok(())
}

#[test]
fn hard_reset_clears_both_displays_and_restores_startup_state_without_losing_scrollback() -> Result<(), GridError> {
    let mut grid = RenditionGrid::new(12, 4, 6)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"\x1b[31mabcdefghijklmnopqrstuvwxYZ\r\nline2\r\nline3\r\n");
    assert_eq!(grid.history_len(), 2);
    assert_eq!(grid.history_row_wrapped(1), Some(true));
    let saved_line = grid.history_row_id(0);
    let saved_rendition = grid.history_rendition(1, 0);
    assert_eq!(saved_rendition.map(|style| style.foreground), Some(Color::Indexed(1)));

    feed.advance(&mut grid, b"\x1b[?1049h\x1b[2;3r\x1b[?6h\x1b[?7l\x1b[3g\x1b[44malt\x1b7");
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('a')));
    grid.clear_row_damage();
    feed.advance(&mut grid, b"\x1b");
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('a')));
    feed.advance(&mut grid, b"c");

    assert_eq!(grid.cursor(), Cursor::default());
    assert!(grid.changed_rows().eq(0..grid.rows()));
    for row in 0..4 {
        for column in 0..12 {
            assert_eq!(grid.cell(row, column), Some(Cell::Blank), "row {row}, column {column}");
        }
    }
    assert_eq!(grid.cell_rendition(1, 0), Some(Rendition::default()));
    assert_eq!(grid.history_len(), 6);
    assert_eq!(grid.history_row_id(0), saved_line);
    assert_eq!(grid.history_cell(0, 0), Some(Cell::Single('a')));
    assert_eq!(grid.history_cell(1, 0), Some(Cell::Single('m')));
    assert_eq!(grid.history_rendition(1, 0), saved_rendition);
    assert_eq!(grid.history_row_wrapped(0), Some(true));
    assert_eq!(grid.history_row_wrapped(1), Some(false));
    assert_eq!(grid.history_cell(2, 0), Some(Cell::Blank));
    assert_eq!(grid.history_cell(3, 0), Some(Cell::Single('a')));
    assert_eq!(grid.history_rendition(3, 0).map(|style| style.background), Some(Color::Indexed(4)));
    assert_eq!(grid.history_cell(4, 0), Some(Cell::Blank));
    assert_eq!(grid.history_cell(5, 0), Some(Cell::Blank));

    feed.advance(&mut grid, b"\x1b8\tN\x1b[1;12HXY");
    assert_eq!(grid.cell(0, 8), Some(Cell::Single('N')));
    assert_eq!(grid.cell(0, 11), Some(Cell::Single('X')));
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('Y')));
    assert_eq!(grid.cell_rendition(0, 8), Some(Rendition::default()));

    feed.advance(&mut grid, b"\x1b[?47h\x1b8");
    assert_eq!(grid.cell(1, 0), Some(Cell::Blank));
    assert_eq!(grid.cell_rendition(1, 0), Some(Rendition::default()));
    assert_eq!(grid.cursor(), Cursor::default());
    feed.advance(&mut grid, b"\x1b[?47l");
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('Y')));
    Ok(())
}

#[test]
fn soft_reset_restores_display_defaults_and_keeps_text_history_and_tabs() -> Result<(), GridError> {
    let mut grid = RenditionGrid::new(6, 4, 4)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"hist\r\none\r\ntwo\r\nthree\r\n");
    assert_eq!(grid.history_len(), 1);
    let history = grid.history_row_id(0);
    feed.advance(&mut grid, b"\x1b[3g\x1b[4G\x1bH\x1b[2;3r\x1b[?6h\x1b[2;3H\x1b[44mS\x1b7\x1b[?7l");
    let before = grid.cursor();
    let blue = Rendition { background: Color::Indexed(4), ..Rendition::default() };
    assert_eq!(grid.cell_rendition(2, 2), Some(blue));
    grid.clear_row_damage();
    feed.advance(&mut grid, b"\x1b[!p");

    assert_eq!(grid.cursor(), before);
    assert_eq!(grid.reported_cursor(), before);
    assert_eq!(grid.history_len(), 1);
    assert_eq!(grid.history_row_id(0), history);
    assert_eq!(grid.history_cell(0, 0), Some(Cell::Single('h')));
    assert_eq!(grid.cell(2, 2), Some(Cell::Single('S')));
    assert_eq!(grid.cell_rendition(2, 2), Some(blue));
    assert!(grid.changed_rows().eq([]));

    feed.advance(&mut grid, b"\x1b[99B");
    assert_eq!(grid.cursor(), Cursor { row: 3, column: 3 });
    feed.advance(&mut grid, b"\x1b[1;6HXY");
    assert_eq!(grid.cell(0, 5), Some(Cell::Single('X')));
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('Y')));
    assert_eq!(grid.cell_rendition(0, 5), Some(Rendition::default()));

    feed.advance(&mut grid, b"\x1b8");
    assert_eq!(grid.cursor(), Cursor::default());
    feed.advance(&mut grid, b"\tN");
    assert_eq!(grid.cell(0, 3), Some(Cell::Single('N')));
    Ok(())
}

#[test]
fn soft_reset_keeps_alternate_output_pending_wrap_and_the_inactive_caret() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 3, 2)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"\x1b[2;2HP");
    let primary = grid.cursor();
    feed.advance(&mut grid, b"\x1b[?1049h\x1b[HABCD\x1b7");
    let alternate = grid.cursor();
    feed.advance(&mut grid, b"\x1b[!p");
    assert_eq!(grid.cursor(), alternate);
    assert_eq!(grid.cell(0, 3), Some(Cell::Single('D')));

    feed.advance(&mut grid, b"X");
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('X')));
    feed.advance(&mut grid, b"\x1b8");
    assert_eq!(grid.cursor(), Cursor::default());

    feed.advance(&mut grid, b"\x1b[?1049l");
    assert_eq!(grid.cursor(), primary);
    assert_eq!(grid.cell(1, 1), Some(Cell::Single('P')));
    assert_eq!(grid.history_len(), 0);
    Ok(())
}

#[test]
fn alternate_hard_reset_uses_the_shared_history_limit_and_keeps_wrapped_row_ids() -> Result<(), GridError> {
    for capacity in [0, 1, 2, 5] {
        let mut grid = Grid::new(4, 3, capacity)?;
        let mut feed = TerminalFeed::new();
        feed.advance(&mut grid, b"stay\r\nP111\r\nP222\r\nP333");
        let previous = grid.history_row_id(0);
        feed.advance(&mut grid, b"\x1b[?47h\x1b[HAAAABBBBCCCC");
        let alternate = grid.row_id(0);
        feed.advance(&mut grid, b"\x1bc");

        let rows = *b"sABC";
        let kept = &rows[rows.len() - capacity.min(rows.len())..];
        assert_eq!(grid.history_len(), kept.len());
        for (row, &glyph) in kept.iter().enumerate() {
            assert_eq!(grid.history_cell(row, 0), Some(Cell::Single(char::from(glyph))));
            assert_eq!(grid.history_row_id(row), if glyph == b's' { previous } else { alternate });
            assert_eq!(grid.history_row_wrapped(row), Some(matches!(glyph, b'A' | b'B')));
        }
        assert_eq!(grid.cursor(), Cursor::default());
        assert_eq!(grid.cell(0, 0), Some(Cell::Blank));
        assert_ne!(grid.row_id(0), alternate);
    }
    Ok(())
}

#[test]
fn alternate_hard_reset_excludes_rows_retained_outside_the_resized_viewport() -> Result<(), GridError> {
    for (position, first) in [(b"".as_slice(), 'i'), (b"\x1b[H".as_slice(), 'a')] {
        let mut grid = Grid::new(4, 4, 5)?;
        let mut feed = TerminalFeed::new();
        feed.advance(&mut grid, b"\x1b[?47habcdefghijkl");
        feed.advance(&mut grid, position);
        let mut grid = grid.resized(4, 1)?;
        let id = grid.row_id(0);
        assert_eq!(grid.cell(0, 0), Some(Cell::Single(first)));

        feed.advance(&mut grid, b"\x1bcZ");
        assert_eq!(grid.history_len(), 1);
        assert_eq!(grid.history_row_id(0), id);
        assert_eq!(grid.history_cell(0, 0), Some(Cell::Single(first)));
        assert_eq!(grid.history_row_wrapped(0), Some(false));
        assert_eq!(grid.cell(0, 0), Some(Cell::Single('Z')));
        assert_ne!(grid.row_id(0), id);
    }
    Ok(())
}

#[test]
fn alternate_hard_reset_preserves_styled_wide_padding_across_another_resize() -> Result<(), GridError> {
    let mut grid = RenditionGrid::new(5, 3, 8)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, "\x1b[?47h\x1b[44m\x1b[2K\x1b[mabcd文".as_bytes());
    let mut grid = grid.resized(6, 3)?;
    let id = grid.row_id(0);
    assert_eq!(grid.cell(0, 4), Some(Cell::Wide('文')));

    feed.advance(&mut grid, b"\x1bc");
    assert_eq!(grid.history_row_id(0), id);
    assert_eq!(grid.history_cell(0, 4), Some(Cell::Wide('文')));
    assert_eq!(grid.history_cell(0, 5), Some(Cell::Continuation));

    let grid = grid.resized(5, 3)?;
    let blue = Rendition { background: Color::Indexed(4), ..Rendition::default() };
    assert_eq!(grid.history_row_id(0), id);
    assert_eq!(grid.history_cell(0, 4), Some(Cell::Blank));
    assert_eq!(grid.history_rendition(0, 4), Some(blue));
    assert_eq!(grid.history_cell(1, 0), Some(Cell::Wide('文')));
    assert_eq!(grid.history_cell(1, 1), Some(Cell::Continuation));
    Ok(())
}

#[test]
fn screen_alignment_fills_the_active_buffer_and_keeps_its_print_modes() -> Result<(), GridError> {
    let mut grid = RenditionGrid::new(12, 6, 4)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"HISTORY\r\n2\r\n3\r\n4\r\n5\r\n6\r\n\x1b[HPRIMARY");
    assert_eq!(grid.history_len(), 1);
    feed.advance(&mut grid, b"\x1b[?1049h\x1b[H\x1b[1;31;44mALT\x1b[3;5r\x1b[?6h\x1b[?7l\x1b[2;3H");
    let before = grid.cursor();
    grid.clear_row_damage();

    feed.advance(&mut grid, b"\x1b#7\x1b#\x18\x1b#");
    assert_eq!(grid.cell(0, 0), Some(Cell::Single('A')));
    assert_eq!(grid.cursor(), before);
    assert_eq!(grid.changed_rows().next(), None);
    feed.advance(&mut grid, b"8");

    assert_eq!(grid.cursor(), Cursor::default());
    assert!(grid.changed_rows().eq(0..6));
    for row in 0..6 {
        for column in 0..12 {
            assert_eq!(grid.cell(row, column), Some(Cell::Single('E')));
            assert_eq!(grid.cell_rendition(row, column), Some(Rendition::default()));
        }
    }
    assert_eq!(grid.history_len(), 0);

    feed.advance(&mut grid, b"\x1b[6;1HQ\x1b[1;12HXY");
    let print_style = Rendition { foreground: Color::Indexed(1), background: Color::Indexed(4), bold: true, ..Rendition::default() };
    assert_eq!(grid.cell(5, 0), Some(Cell::Single('Q')));
    assert_eq!(grid.cell_rendition(5, 0), Some(print_style));
    assert_eq!(grid.cell(0, 11), Some(Cell::Single('Y')));
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('E')));
    feed.advance(&mut grid, b"\x1b[2;4r\x1b[1;1H");
    assert_eq!(grid.cursor(), Cursor { row: 1, column: 0 });

    feed.advance(&mut grid, b"\x1b[?1049l");
    assert_eq!(grid.cell(0, 0), Some(Cell::Single('P')));
    assert_eq!(grid.history_cell(0, 0), Some(Cell::Single('H')));
    assert_eq!(grid.history_len(), 1);
    Ok(())
}

#[test]
fn screen_alignment_leaves_saved_cells_and_breaks_the_old_wrap_link() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 2, 2)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"abcdefghijkl");
    let saved = grid.history_row_id(0);
    assert_eq!(grid.history_len(), 1);
    assert_eq!(grid.history_row_wrapped(0), Some(true));

    feed.advance(&mut grid, b"\x1b#8");

    assert_eq!(grid.history_len(), 1);
    assert_eq!(grid.history_row_id(0), saved);
    assert_eq!(grid.history_cell(0, 3), Some(Cell::Single('d')));
    assert_eq!(grid.history_row_wrapped(0), Some(false));
    assert_ne!(grid.row_id(0), saved);
    assert_eq!(grid.cell(0, 0), Some(Cell::Single('E')));
    Ok(())
}

#[test]
fn entering_1049_clears_the_alternate_cells_and_keeps_the_cursor_position() -> Result<(), GridError> {
    let mut grid = Grid::new(5, 3, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"\x1b[?47hstale\x1b[?47l\x1b[2;3H\x1b[?1049hX");
    assert_eq!(grid.cell(0, 0), Some(Cell::Blank));
    assert_eq!(grid.cell(1, 2), Some(Cell::Single('X')));
    assert_eq!(grid.cursor(), Cursor { row: 1, column: 3 });
    feed.advance(&mut grid, b"\x1b[?1049l");
    assert_eq!(grid.cursor(), Cursor { row: 1, column: 2 });
    Ok(())
}

#[test]
fn cursor_saves_are_screen_local_and_restore_origin_and_pending_wrap() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 4, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"\x1b[4;3H\x1b8");
    assert_eq!(grid.cursor(), Cursor::default());
    feed.advance(&mut grid, b"\x1b[2;4r\x1b[?6h\x1b[2;4HX\x1b7\x1b[?47h\x1b[?6l\x1b[1;2H\x1b[s\x1b[4;4H\x1b[u");
    assert_eq!(grid.cursor(), Cursor { row: 0, column: 1 });
    feed.advance(&mut grid, b"\x1b[?47l\x1b[?1048l");
    assert_eq!(grid.cursor(), Cursor { row: 2, column: 3 });
    assert_eq!(grid.reported_cursor(), Cursor { row: 1, column: 3 });
    feed.advance(&mut grid, b"Y\x1b[?1048h\x1b[1;4H\x1b[1u");
    assert_eq!(grid.cell(3, 0), Some(Cell::Single('Y')));
    assert_eq!(grid.reported_cursor(), Cursor { row: 0, column: 3 });
    feed.advance(&mut grid, b"\x1b[?1048l");
    assert_eq!(grid.reported_cursor(), Cursor { row: 2, column: 1 });
    Ok(())
}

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

#[test]
fn cursor_addressing_clips_to_the_screen_and_precedes_queries() -> Result<(), GridError> {
    let bytes = b"12345\x1b[0;0H!\x1b[999;999fZ\x1b[6n\x1b[0FX\x1b[1:2H\x1b[1;2;3H\x1b[?1H\x1b[6n";
    for split in 0..=bytes.len() {
        let mut grid = Grid::new(5, 3, 1)?;
        let mut feed = TerminalFeed::new();
        let mut answers = Vec::new();
        let (first, rest) = bytes.split_at(split);
        for part in [first, rest] {
            feed.advance_with_queries(&mut grid, part, |model, query| {
                assert_eq!(query, TerminalQuery::CursorPosition);
                answers.push(model.cursor());
            });
        }
        assert_eq!(answers, [Cursor { row: 2, column: 4 }, Cursor { row: 1, column: 1 }], "split at {split}");
        assert_eq!(grid.cell(0, 0), Some(Cell::Single('!')));
        assert_eq!(grid.cell(1, 0), Some(Cell::Single('X')));
        assert_eq!(grid.cell(2, 4), Some(Cell::Single('Z')));
        assert_eq!(grid.history_len(), 0);
    }
    Ok(())
}

#[test]
fn erase_preserves_the_cursor_and_damages_only_changed_rows() -> Result<(), GridError> {
    let mut grid = Grid::new(6, 3, 3)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, "ab文de\r\nuvwxyz\r\nlast".as_bytes());
    grid.clear_row_damage();
    feed.advance(&mut grid, b"\x1b[1;4H\x1b[K");
    assert_eq!(grid.changed_rows().collect::<Vec<_>>(), [0]);
    assert_eq!(grid.cell(0, 1), Some(Cell::Single('b')));
    assert_eq!(grid.cell(0, 2), Some(Cell::Blank));
    assert_eq!(grid.cell(0, 3), Some(Cell::Blank));
    assert_eq!(grid.cursor(), Cursor { row: 0, column: 3 });

    grid.clear_row_damage();
    feed.advance(&mut grid, b"\x1b[2;3H\x1b[1J");
    assert_eq!(grid.changed_rows().collect::<Vec<_>>(), [0, 1]);
    assert_eq!(grid.cell(0, 1), Some(Cell::Blank));
    assert_eq!(grid.cell(1, 2), Some(Cell::Blank));
    assert_eq!(grid.cell(1, 3), Some(Cell::Single('x')));
    assert_eq!(grid.cell(2, 0), Some(Cell::Single('l')));
    assert_eq!(grid.cursor(), Cursor { row: 1, column: 2 });

    feed.advance(&mut grid, b"\x1b[3;1H\r\nnext");
    assert_eq!(grid.history_len(), 1);
    grid.clear_row_damage();
    feed.advance(&mut grid, b"\x1b[3J");
    assert_eq!(grid.history_len(), 0);
    assert_eq!(grid.changed_rows().next(), None);
    assert_eq!(grid.cell(2, 0), Some(Cell::Single('n')));
    Ok(())
}

#[test]
fn partial_scrolling_preserves_rows_outside_the_margins() -> Result<(), GridError> {
    // The second screen crosses the physical history ring boundary inside its margins.
    for initial_scrolls in [0, 5] {
        check_partial_scrolling(initial_scrolls)?;
    }
    Ok(())
}

fn check_partial_scrolling(initial_scrolls: usize) -> Result<(), GridError> {
    let mut grid = Grid::new(4, 5, 3)?;
    let mut feed = TerminalFeed::new();
    for _ in 0..initial_scrolls {
        feed.advance(&mut grid, b"\x1b[5H\n");
    }
    let previous_history = grid.history_len();
    feed.advance(&mut grid, b"\x1b[HHEAD\x1b[2HBbbb\x1b[3HCccc\x1b[4HDddd\x1b[5HTAIL");
    feed.advance(&mut grid, b"\x1b[2;4r");
    assert_eq!(grid.cursor(), Cursor { row: 0, column: 0 });

    grid.clear_row_damage();
    feed.advance(&mut grid, b"\x1b[4H\x1bD");
    assert_eq!(grid.changed_rows().collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(grid.cell(0, 0), Some(Cell::Single('H')));
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('C')));
    assert_eq!(grid.cell(2, 0), Some(Cell::Single('D')));
    assert_eq!(grid.cell(3, 0), Some(Cell::Blank));
    assert_eq!(grid.cell(4, 0), Some(Cell::Single('T')));
    assert_eq!(grid.history_len(), previous_history);

    grid.clear_row_damage();
    feed.advance(&mut grid, b"\x1b[2H\x1bM");
    assert_eq!(grid.changed_rows().collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(grid.cell(0, 0), Some(Cell::Single('H')));
    assert_eq!(grid.cell(1, 0), Some(Cell::Blank));
    assert_eq!(grid.cell(2, 0), Some(Cell::Single('C')));
    assert_eq!(grid.cell(3, 0), Some(Cell::Single('D')));
    assert_eq!(grid.cell(4, 0), Some(Cell::Single('T')));
    assert_eq!(grid.history_len(), previous_history);

    feed.advance(&mut grid, b"\x1b[r\x1b[5H\n");
    assert_eq!(grid.history_len(), (previous_history + 1).min(3));
    assert_eq!(grid.history_cell(grid.history_len() - 1, 0), Some(Cell::Single('H')));
    Ok(())
}

#[test]
fn origin_mode_reports_margin_relative_rows_and_resets_home() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 5, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"\x1b[2;4r\x1b[99B");
    assert_eq!(grid.cursor(), Cursor { row: 3, column: 0 });

    let mut reports = Vec::new();
    feed.advance_with_queries(&mut grid, b"\x1b[?6;25h\x1b[6n\x1b[99;99H\x1b[6n\x1b[?6l\x1b[6n", |model, query| {
        assert_eq!(query, TerminalQuery::CursorPosition);
        reports.push((model.cursor(), model.reported_cursor()));
    });
    assert_eq!(
        reports,
        [
            (Cursor { row: 1, column: 0 }, Cursor { row: 0, column: 0 }),
            (Cursor { row: 3, column: 3 }, Cursor { row: 2, column: 3 }),
            (Cursor { row: 0, column: 0 }, Cursor { row: 0, column: 0 }),
        ]
    );
    Ok(())
}

#[test]
fn resize_keeps_the_reflowed_origin_mode_cursor_addressable() -> Result<(), GridError> {
    let mut grid = Grid::new(2, 5, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"abcdef\x1b[3;4r\x1b[?6h");

    let mut wide = grid.resized(6, 5)?;
    let position = wide.cursor();
    assert_eq!(position, Cursor { row: 0, column: 4 });
    assert_eq!(row_cells(&wide, 0), ['a', 'b', 'c', 'd', 'e', 'f'].map(Cell::Single));
    assert_eq!(wide.reported_cursor(), position);
    feed.advance(&mut wide, b"\x1b[1;5H");
    assert_eq!(wide.cursor(), position);
    feed.advance(&mut wide, b"\x1b[3;4r");
    assert_eq!(wide.cursor(), Cursor { row: 2, column: 0 });
    Ok(())
}

#[test]
fn resize_keeps_compatible_margins_with_and_without_origin_mode() -> Result<(), GridError> {
    let mut grid = Grid::new(2, 5, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"\x1b[3;4r\x1b[?6h");
    let mut wide = grid.resized(6, 5)?;
    feed.advance(&mut wide, b"\x1b[99H");
    assert_eq!(wide.cursor(), Cursor { row: 3, column: 0 });

    feed.advance(&mut grid, b"\x1b[?6l");
    let mut wide = grid.resized(6, 5)?;
    assert_eq!(wide.cursor(), Cursor::default());
    feed.advance(&mut wide, b"\x1b[99B");
    assert_eq!(wide.cursor(), Cursor { row: 3, column: 0 });
    Ok(())
}

#[test]
fn restoring_a_saved_cursor_clamped_to_the_origin_margin_cancels_pending_wrap() -> Result<(), GridError> {
    let mut grid = Grid::new(6, 5, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"\x1b[2;3r\x1b[?6h\x1b[2Habcdef\x1b7\x1b[H");

    // The active cursor stays inside the margins while the saved caret reflows below them.
    let mut narrow = grid.resized(3, 5)?;
    assert_eq!(narrow.cursor(), Cursor { row: 1, column: 0 });
    assert_eq!(narrow.cell(3, 0), Some(Cell::Single('d')));
    feed.advance(&mut narrow, b"\x1b8");
    assert_eq!(narrow.cursor(), Cursor { row: 2, column: 2 });

    feed.advance(&mut narrow, b"X");
    assert_eq!(row_cells(&narrow, 2), ['a', 'b', 'X'].map(Cell::Single));
    assert_eq!(row_cells(&narrow, 1), [Cell::Blank; 3]);
    assert_eq!(row_cells(&narrow, 3), ['d', 'e', 'f'].map(Cell::Single));
    Ok(())
}

#[test]
fn scrolling_after_resize_uses_the_configured_history_limit() -> Result<(), GridError> {
    let mut feed = TerminalFeed::new();
    let mut hidden_history = Grid::new(4, 2, 0)?;
    feed.advance(&mut hidden_history, b"abcdefgh");
    let mut narrow = hidden_history.resized(2, 2)?;
    assert_eq!(narrow.history_len(), 2);
    feed.advance(&mut narrow, b"\x1b[3J\r\nx");
    assert_eq!(narrow.history_len(), 0);
    assert_eq!(narrow.cell(1, 0), Some(Cell::Single('x')));

    let mut limited = Grid::new(4, 2, 1)?;
    let line = limited.row_id(0).ok_or(GridError::Empty)?;
    feed.advance(&mut limited, b"abcdefgh");
    let mut narrow = limited.resized(2, 2)?;
    feed.advance(&mut narrow, b"\r\nx");
    assert_eq!(narrow.history_len(), 1);
    assert_eq!(narrow.history_cell(0, 0), Some(Cell::Single('e')));
    assert_eq!(narrow.history_row_id(0), Some(line));
    Ok(())
}

#[test]
fn reflow_keeps_a_blank_line_inserted_after_soft_wrapped_text() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 4, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"abcdef\x1b[2;1H\x1b[L");
    let narrow = grid.reflow_viewport(3, 4)?;
    let mut first_cells = [Cell::Blank; 4];
    for (row, cell) in first_cells.iter_mut().enumerate() {
        let mut cells = [Cell::Blank; 3];
        assert!(narrow.copy_stored_row(row, &mut cells));
        *cell = cells[0];
    }
    assert_eq!(first_cells, [Cell::Single('a'), Cell::Single('d'), Cell::Blank, Cell::Single('e')]);
    Ok(())
}

#[test]
fn deleting_the_head_of_a_wrapped_line_keeps_the_surviving_identity() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 3, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"abcdef");
    let line = grid.row_id(0).ok_or(GridError::Empty)?;
    assert_eq!(grid.row_id(1), Some(line));
    feed.advance(&mut grid, b"\x1b[H\x1b[M");
    assert_eq!(grid.cell(0, 0), Some(Cell::Single('e')));
    assert_eq!(grid.row_id(0), Some(line));
    Ok(())
}

#[test]
fn deleting_through_the_bottom_margin_preserves_the_line_below_it() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 3, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"x\r\nabcde");
    let line = grid.row_id(1).ok_or(GridError::Empty)?;
    assert_eq!(grid.row_id(2), Some(line));

    feed.advance(&mut grid, b"\x1b[1;2r\x1b[2H\x1b[M");
    assert_eq!(grid.cell(2, 0), Some(Cell::Single('e')));
    assert_eq!(grid.row_id(2), Some(line));
    assert_eq!(row_cells(&grid, 1), [Cell::Blank; 4]);
    assert_eq!(grid.row_wrapped(1), Some(false));
    assert_ne!(grid.row_id(1), Some(line));
    Ok(())
}

#[test]
fn deleting_a_wrapped_middle_row_keeps_the_original_head_above_the_deleted_range() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 3, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"abcdefghi");
    let line = grid.row_id(0).ok_or(GridError::Empty)?;
    assert_eq!(grid.row_id(2), Some(line));

    feed.advance(&mut grid, b"\x1b[1;2r\x1b[2H\x1b[M");
    assert_eq!(grid.row_id(0), Some(line));
    assert_eq!(grid.row_wrapped(0), Some(false));
    assert_eq!(grid.cell(2, 0), Some(Cell::Single('i')));
    assert_ne!(grid.row_id(2), Some(line));
    assert_ne!(grid.row_id(2), grid.row_id(1));
    Ok(())
}

#[test]
fn scrolling_down_keeps_the_identity_below_a_removed_bottom_margin_head() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 4, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"x\r\ny\r\nabcde");
    let line = grid.row_id(2).ok_or(GridError::Empty)?;
    assert_eq!(grid.row_id(3), Some(line));

    feed.advance(&mut grid, b"\x1b[1;3r\x1b[2T");
    assert_eq!(grid.cell(3, 0), Some(Cell::Single('e')));
    assert_eq!(grid.row_id(3), Some(line));
    assert_eq!(grid.cell(2, 0), Some(Cell::Single('x')));
    for row in 0..2 {
        assert_eq!(row_cells(&grid, row), [Cell::Blank; 4]);
        assert_eq!(grid.row_wrapped(row), Some(false));
        assert_ne!(grid.row_id(row), Some(line));
    }
    Ok(())
}

#[test]
fn scrolling_down_keeps_the_original_identity_on_a_surviving_head() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 3, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"abcdefghi");
    let line = grid.row_id(0).ok_or(GridError::Empty)?;
    assert_eq!(grid.row_id(2), Some(line));

    feed.advance(&mut grid, b"\x1b[1;2r\x1b[T");
    assert_eq!(grid.row_id(1), Some(line));
    assert_eq!(grid.row_wrapped(1), Some(false));
    assert_eq!(grid.cell(2, 0), Some(Cell::Single('i')));
    assert_ne!(grid.row_id(2), Some(line));
    Ok(())
}

#[test]
fn scrolling_down_keeps_a_retained_continuation_and_its_saved_caret() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 4, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"x\r\nabcdefghijkl\x1b7\x1b[2H");
    let line = grid.row_id(1).ok_or(GridError::Empty)?;
    assert_eq!(grid.row_id(3), Some(line));
    let mut short = grid.resized(4, 3)?;
    feed.advance(&mut short, b"\x1b[2T");

    let mut restored = short.resized(4, 4)?;
    assert_eq!(restored.row_id(3), Some(line));
    assert_eq!(restored.cell(3, 0), Some(Cell::Single('i')));
    feed.advance(&mut restored, b"\x1b8");
    assert_eq!(restored.cursor(), Cursor { row: 3, column: 3 });
    Ok(())
}

#[test]
fn deleting_a_line_head_keeps_its_retained_continuation_and_saved_caret() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 4, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"x\r\nabcdefghijkl\x1b7\x1b[2H");
    let line = grid.row_id(1).ok_or(GridError::Empty)?;
    let mut narrow = grid.resized(4, 3)?;
    feed.advance(&mut narrow, b"\x1b[2M");

    let mut restored = narrow.resized(4, 4)?;
    assert_eq!(restored.row_id(3), Some(line));
    assert_eq!(restored.cell(3, 0), Some(Cell::Single('i')));
    feed.advance(&mut restored, b"\x1b8");
    assert_eq!(restored.cursor(), Cursor { row: 3, column: 3 });
    Ok(())
}

#[test]
fn trimming_resize_history_preserves_a_saved_cursor_on_a_surviving_row() -> Result<(), GridError> {
    let mut grid = Grid::new(6, 2, 2)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"abcdefghijkl\x1b[2;1H\x1b7\x1b[2;6H");
    let mut narrow = grid.resized(2, 2)?;
    feed.advance(&mut narrow, b"\r\nx");
    assert_eq!(narrow.history_len(), 2);
    assert_eq!(narrow.history_cell(0, 0), Some(Cell::Single('g')));

    let mut restored = narrow.resized(6, 3)?;
    feed.advance(&mut restored, b"\x1b8");
    let cursor = restored.cursor();
    assert_eq!(restored.cell(cursor.row, cursor.column), Some(Cell::Single('g')));
    Ok(())
}

#[test]
fn deleting_across_a_hard_break_keeps_the_surviving_lines_separate() -> Result<(), GridError> {
    let mut grid = Grid::new(2, 5, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"ABCD\r\nEFGH\r\nZZ");
    let first = grid.row_id(0).ok_or(GridError::Empty)?;
    let second = grid.row_id(2).ok_or(GridError::Empty)?;
    feed.advance(&mut grid, b"\x1b[2;1H\x1b[2M");
    assert_eq!(grid.row_id(0), Some(first));
    assert_eq!(grid.row_id(1), Some(second));
    assert_eq!(grid.cell(1, 0), Some(Cell::Single('G')));
    Ok(())
}

#[test]
fn reflow_cuts_only_stale_wraps_when_a_full_screen_scroll_loses_retained_rows() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 3, 3)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"abcdefghijkl\x1b[2;4H");
    for input in [b"\x1b[S\rX".as_slice(), b"\r\nX".as_slice()] {
        let mut narrow = grid.resized(4, 2)?;
        feed.advance(&mut narrow, input);
        assert_eq!(narrow.row_wrapped(0), Some(false));
        let line = narrow.reflow_line(2, 12)?.ok_or(GridError::Empty)?;
        let mut cells = [Cell::Blank; 12];
        assert!(line.copy_row(0, &mut cells));
        assert_eq!(cells[0], Cell::Single('X'));
    }

    let mut narrow = grid.resized(4, 2)?;
    feed.advance(&mut narrow, b"HX");
    assert_eq!(narrow.row_wrapped(0), Some(true));
    let line = narrow.reflow_line(2, 12)?.ok_or(GridError::Empty)?;
    let mut cells = [Cell::Blank; 12];
    assert!(line.copy_row(0, &mut cells));
    assert_eq!(cells[0], Cell::Single('a'));
    assert_eq!(cells[8], Cell::Single('X'));
    Ok(())
}

#[test]
fn reflow_preserves_the_blank_below_an_explicit_partial_scroll() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 5, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"abcdefghijklmn\x1b[2;3r\x1b[S");
    assert_eq!(grid.cell(2, 0), Some(Cell::Blank));
    let reflow = grid.reflow_viewport(4, 5)?;
    let mut cells = [Cell::Blank; 4];
    assert!(reflow.copy_stored_row(2, &mut cells));
    assert_eq!(cells, [Cell::Blank; 4]);
    assert!(reflow.copy_stored_row(3, &mut cells));
    assert_eq!(cells[0], Cell::Single('m'));
    Ok(())
}

#[test]
fn reflow_keeps_a_real_wrap_that_scrolls_at_the_partial_bottom_margin() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 5, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"\x1b[2;3r\x1b[3;1Habcde");
    assert_eq!(grid.row_wrapped(1), Some(true));
    assert_eq!(grid.cell(2, 0), Some(Cell::Single('e')));
    let line = grid.reflow_line(1, 3)?.ok_or(GridError::Empty)?;
    let mut continuation = [Cell::Blank; 3];
    assert!(line.copy_row(1, &mut continuation));
    assert_eq!(continuation, [Cell::Single('d'), Cell::Single('e'), Cell::Blank]);
    Ok(())
}

#[test]
fn typing_below_the_bottom_margin_keeps_retained_output_separate_through_resize() -> Result<(), GridError> {
    let mut grid = Grid::new(4, 4, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"\x1b[4;1Htail\x1b[1;2r\x1b[3;1H");
    let tail = grid.row_id(3).ok_or(GridError::Empty)?;
    let mut short = grid.resized(4, 3)?;

    feed.advance(&mut short, b"abcdX");
    assert_eq!(short.cursor(), Cursor { row: 2, column: 1 });
    assert_eq!(row_cells(&short, 2), ['X', 'b', 'c', 'd'].map(Cell::Single));
    assert_eq!(short.row_wrapped(2), Some(false));

    let wide = short.resized(8, 4)?;
    assert_eq!(wide.cell(2, 4), Some(Cell::Blank));
    assert_eq!(wide.row_id(3), Some(tail));
    assert_eq!(&row_cells(&wide, 3)[..4], &['t', 'a', 'i', 'l'].map(Cell::Single));
    Ok(())
}

#[test]
fn rendition_is_selected_at_grid_construction() -> Result<(), GridError> {
    let mut scalar = Grid::new(5, 2, 2)?;
    let mut styled = RenditionGrid::new(5, 2, 2)?;
    let input = b"\x1b[31mA\x1b[mB";
    TerminalFeed::new().advance(&mut scalar, input);
    TerminalFeed::new().advance(&mut styled, input);

    assert_eq!([scalar.cell(0, 0), scalar.cell(0, 1)], [Some(Cell::Single('A')), Some(Cell::Single('B'))]);
    assert_eq!([scalar.cell(0, 0), scalar.cell(0, 1)], [styled.cell(0, 0), styled.cell(0, 1)]);
    assert_eq!(scalar.cursor(), styled.cursor());
    assert_eq!(scalar.rendition_runs(0).next(), None);
    let red = Rendition { foreground: Color::Indexed(1), ..Rendition::default() };
    assert!(styled.rendition_runs(0).eq([(0..1, red)]));
    Ok(())
}

#[test]
fn styled_wide_cells_and_scrollback_preserve_the_original_rendition() -> Result<(), GridError> {
    let mut grid = RenditionGrid::new(5, 2, 2)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, "\x1b[1;4:2;38:2::255:128:0;48:5:200;58;2;1;2;3m文\x1b[mX\r\nnew\r\nlast".as_bytes());
    let style = Rendition {
        foreground: Color::Rgb([255, 128, 0]),
        background: Color::Indexed(200),
        underline_color: Color::Rgb([1, 2, 3]),
        underline: Underline::Double,
        bold: true,
        ..Rendition::default()
    };
    assert_eq!(grid.history_cell(0, 0), Some(Cell::Wide('文')));
    assert_eq!(grid.history_cell(0, 1), Some(Cell::Continuation));
    assert_eq!(grid.history_rendition(0, 0), Some(style));
    assert_eq!(grid.history_rendition(0, 1), Some(style));
    assert_eq!(grid.history_rendition(0, 2), Some(Rendition::default()));
    assert_eq!(grid.cell_rendition(0, 0), Some(Rendition::default()));
    assert_eq!(grid.cell_rendition(0, 5), None);
    Ok(())
}

#[test]
fn resize_preserves_rendition_on_wide_glyphs_and_rows_retained_below_the_view() -> Result<(), GridError> {
    let mut grid = RenditionGrid::new(6, 4, 2)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, "\x1b[31mab文\x1b[mZ\x1b[3;1H\x1b[44mT\x1b[m\x1b[1;1H".as_bytes());
    let restored = grid.resized(3, 1)?.resized(6, 4)?;
    let red = Rendition { foreground: Color::Indexed(1), ..Rendition::default() };
    let blue = Rendition { background: Color::Indexed(4), ..Rendition::default() };
    assert_eq!(restored.cell(0, 2), Some(Cell::Wide('文')));
    assert_eq!(restored.cell_rendition(0, 2), Some(red));
    assert_eq!(restored.cell_rendition(0, 3), Some(red));
    assert_eq!(restored.cell_rendition(0, 4), Some(Rendition::default()));
    assert_eq!(restored.cell(2, 0), Some(Cell::Single('T')));
    assert_eq!(restored.cell_rendition(2, 0), Some(blue));
    Ok(())
}

#[test]
fn resize_keeps_the_background_of_wide_wrap_padding_without_adding_a_cell() -> Result<(), GridError> {
    let mut grid = RenditionGrid::new(5, 3, 2)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, "\x1b[44m\x1b[2Kabcd文\x1b[m".as_bytes());
    let blue = Rendition { background: Color::Indexed(4), ..Rendition::default() };
    assert_eq!(grid.cell(0, 4), Some(Cell::Blank));
    assert_eq!(grid.cell_rendition(0, 4), Some(blue));

    let same_width = grid.resized(5, 3)?;
    assert_eq!(same_width.cell(0, 4), Some(Cell::Blank));
    assert_eq!(same_width.cell_rendition(0, 4), Some(blue));
    assert_eq!(same_width.cell(1, 0), Some(Cell::Wide('文')));

    let wider = same_width.resized(6, 3)?;
    assert_eq!(wider.cell(0, 4), Some(Cell::Wide('文')));
    assert_eq!(wider.cell(0, 5), Some(Cell::Continuation));
    assert_eq!(wider.cell_rendition(0, 4), Some(blue));
    Ok(())
}

#[test]
fn wrap_padding_survives_a_width_round_trip_until_its_glyph_is_overwritten() -> Result<(), GridError> {
    let mut grid = RenditionGrid::new(5, 3, 2)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, "\x1b[44m\x1b[2K\x1b[mabcd文".as_bytes());
    let blue = Rendition { background: Color::Indexed(4), ..Rendition::default() };
    assert_eq!(grid.cell(0, 4), Some(Cell::Blank));
    assert_eq!(grid.cell_rendition(0, 4), Some(blue));

    let mut wider = grid.resized(6, 3)?;
    assert_eq!(wider.cell(0, 4), Some(Cell::Wide('文')));
    assert_eq!(wider.cell_rendition(0, 4), Some(Rendition::default()));
    let restored = wider.resized(5, 3)?;
    assert_eq!(restored.cell(0, 4), Some(Cell::Blank));
    assert_eq!(restored.cell_rendition(0, 4), Some(blue));

    feed.advance(&mut wider, "\x1b[1;5H文".as_bytes());
    let edited = wider.resized(5, 3)?;
    assert_eq!(edited.cell(1, 0), Some(Cell::Wide('文')));
    assert_eq!(edited.cell_rendition(0, 4), Some(Rendition::default()));
    Ok(())
}

#[test]
fn inserting_or_deleting_cells_preserves_padding_for_a_surviving_wide_glyph() -> Result<(), GridError> {
    let mut grid = RenditionGrid::new(5, 3, 2)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, "\x1b[44m\x1b[2K\x1b[mabcd文".as_bytes());
    let blue = Rendition { background: Color::Indexed(4), ..Rendition::default() };

    let mut deleted = grid.resized(8, 3)?;
    feed.advance(&mut deleted, b"\x1b[1;2H\x1b[P");
    let deleted = deleted.resized(4, 3)?;
    assert_eq!(deleted.cell(0, 1), Some(Cell::Single('c')));
    assert_eq!(deleted.cell(1, 0), Some(Cell::Wide('文')));

    let mut inserted = grid.resized(8, 3)?;
    feed.advance(&mut inserted, b"\x1b[1;2H\x1b[@");
    let inserted = inserted.resized(6, 3)?;
    assert_eq!(inserted.cell(0, 1), Some(Cell::Blank));
    assert_eq!(inserted.cell(1, 0), Some(Cell::Wide('文')));
    assert_eq!([deleted.cell_rendition(0, 3), inserted.cell_rendition(0, 5)], [Some(blue), Some(blue)]);
    Ok(())
}

#[test]
fn background_erase_marks_blank_rows_and_saved_cursor_restores_style() -> Result<(), GridError> {
    let mut grid = RenditionGrid::new(4, 3, 0)?;
    let mut feed = TerminalFeed::new();
    grid.clear_row_damage();
    feed.advance(&mut grid, b"\x1b[44;38;5;17m\x1b7\x1b[K");
    assert_eq!(grid.changed_rows().collect::<Vec<_>>(), [0]);
    assert_eq!(grid.cell(0, 0), Some(Cell::Blank));
    assert_eq!(grid.cell_rendition(0, 0), Some(Rendition { background: Color::Indexed(4), ..Rendition::default() }));
    feed.advance(&mut grid, b"\x1b[?1049h\x1b[mZ\x1b[?1049lX");
    assert_eq!(grid.cell(0, 0), Some(Cell::Single('X')));
    assert_eq!(grid.cell_rendition(0, 0), Some(Rendition { foreground: Color::Indexed(17), background: Color::Indexed(4), ..Rendition::default() }));
    Ok(())
}

#[test]
fn reused_style_rows_start_with_default_attributes() -> Result<(), GridError> {
    let mut grid = RenditionGrid::new(3, 2, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"\x1b[31mA\x1b[m\r\n\x1b[32mB\x1b[m\r\n\x1b[34mC\x1b[m");
    assert_eq!(grid.cell_rendition(0, 0), Some(Rendition { foreground: Color::Indexed(2), ..Rendition::default() }));
    assert_eq!(grid.cell_rendition(1, 0), Some(Rendition { foreground: Color::Indexed(4), ..Rendition::default() }));
    assert_eq!(grid.cell_rendition(1, 1), Some(Rendition::default()));
    for _ in 0..16 {
        feed.advance(&mut grid, b"\r\n\x1b[38:2:33:66:99mA\x1b[m");
    }
    assert_eq!(grid.cell_rendition(1, 0), Some(Rendition { foreground: Color::Rgb([33, 66, 99]), ..Rendition::default() }));
    assert_eq!(grid.cell_rendition(1, 1), Some(Rendition::default()));
    Ok(())
}

#[test]
fn writing_a_different_style_in_the_middle_preserves_both_sides_of_the_span() -> Result<(), GridError> {
    let mut grid = RenditionGrid::new(5, 2, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"\x1b[31mabcde\x1b[m\x1b[3GZ");
    let red = Rendition { foreground: Color::Indexed(1), ..Rendition::default() };
    assert_eq!(grid.cell_rendition(0, 1), Some(red));
    assert_eq!(grid.cell(0, 2), Some(Cell::Single('Z')));
    assert_eq!(grid.cell_rendition(0, 2), Some(Rendition::default()));
    assert_eq!(grid.cell_rendition(0, 3), Some(red));
    assert!(grid.rendition_runs(0).eq([(0..2, red), (3..5, red)]));
    feed.advance(&mut grid, b"\x1b[44m\x1b[2K");
    let blue = Rendition { background: Color::Indexed(4), ..Rendition::default() };
    assert_eq!(grid.cell_rendition(0, 4), Some(blue));
    assert_eq!(grid.cell_rendition(1, 4), Some(Rendition::default()));
    assert!(grid.rendition_runs(0).eq([(0..5, blue)]));
    assert_eq!(grid.rendition_runs(1).next(), None);
    Ok(())
}

#[test]
fn terminal_tabs_preserve_an_already_pending_wrap() -> Result<(), GridError> {
    let mut outcomes = Vec::new();
    for tab in [b"\t".as_slice(), b"\x1b[I", b"\x1b[Z"] {
        let mut grid = Grid::new(12, 2, 0)?;
        let mut feed = TerminalFeed::new();
        feed.advance(&mut grid, b"abcdefghijkl");
        feed.advance(&mut grid, tab);
        let tabbed = grid.cursor();
        feed.advance(&mut grid, b"X");
        outcomes.push((tabbed, grid.cursor(), grid.cell(1, 0), grid.cell(0, 11)));
    }

    let wrapped_cursor = Cursor { row: 1, column: 1 };
    let cell = Some(Cell::Single('X'));
    let previous = Some(Cell::Single('l'));
    assert_eq!(
        outcomes,
        [
            (Cursor { row: 0, column: 11 }, wrapped_cursor, cell, previous),
            (Cursor { row: 0, column: 11 }, wrapped_cursor, cell, previous),
            (Cursor { row: 0, column: 8 }, wrapped_cursor, cell, previous),
        ]
    );
    Ok(())
}

#[test]
fn terminal_reflow_keeps_pending_wrap_at_a_backward_tab_stop() -> Result<(), GridError> {
    let mut observed = Vec::new();
    for line in ["abcdefghijkl", "abcdefg文jkl"] {
        for (saved, width) in [(false, 12), (true, 12), (false, 9), (true, 9)] {
            let mut grid = Grid::new(12, 2, 0)?;
            let mut feed = TerminalFeed::new();
            feed.advance(&mut grid, line.as_bytes());
            feed.advance(&mut grid, b"\x1b[Z");
            if saved {
                feed.advance(&mut grid, b"\x1b7\x1b[H");
            }

            let mut grown = grid.resized(width, 3)?;
            if width != 12 {
                grown = grown.resized(12, 3)?;
            }
            if saved {
                feed.advance(&mut grown, b"\x1b8");
            }
            let projected = grown.cursor();
            feed.advance(&mut grown, b"X");
            observed.push((projected, grown.cursor(), grown.cell(1, 0), grown.cell(0, 11)));
        }
    }
    let expected = (Cursor { row: 0, column: 8 }, Cursor { row: 1, column: 1 }, Some(Cell::Single('X')), Some(Cell::Single('l')));
    assert_eq!(observed, [expected; 8]);
    Ok(())
}

#[test]
fn repeat_graphic_keeps_the_base_and_uses_the_current_rendition() -> Result<(), GridError> {
    let mut grid = RenditionGrid::new(6, 3, 2)?;
    let mut feed = TerminalFeed::new();
    for byte in "\x1b[b\x1b[31m文\u{301}\r\x1b[32m\x1b[2C\x1b[b\x1b[0b".as_bytes() {
        feed.advance(&mut grid, std::slice::from_ref(byte));
    }
    let red = Rendition { foreground: Color::Indexed(1), ..Rendition::default() };
    let green = Rendition { foreground: Color::Indexed(2), ..Rendition::default() };
    for (column, rendition) in [(0, red), (2, green), (4, green)] {
        assert_eq!(grid.cell(0, column), Some(Cell::Wide('文')));
        assert_eq!(grid.cell(0, column + 1), Some(Cell::Continuation));
        assert_eq!(grid.cell_rendition(0, column), Some(rendition));
        assert_eq!(grid.cell_rendition(0, column + 1), Some(rendition));
    }
    assert_eq!(grid.cell(1, 0), Some(Cell::Blank));
    Ok(())
}

#[test]
fn repeat_graphic_retains_the_last_printed_graphic_after_hard_reset() -> Result<(), GridError> {
    let mut grid = Grid::new(3, 2, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"Q\x1bc");
    assert_eq!(grid.cell(0, 0), Some(Cell::Blank));
    feed.advance(&mut grid, b"\x1b[b");
    assert_eq!(grid.cell(0, 0), Some(Cell::Single('Q')));
    assert_eq!(grid.cell(0, 1), Some(Cell::Blank));
    Ok(())
}

#[test]
fn repeat_graphic_is_capped_by_the_resized_viewport() -> Result<(), GridError> {
    let mut grid = Grid::new(9, 4, 2)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"r");
    let mut resized = grid.resized(3, 2)?;
    feed.advance(&mut resized, b"\x1b[65535b");
    assert_eq!(resized.history_len(), 1);
    assert_eq!(resized.cursor(), Cursor { row: 1, column: 1 });
    assert_eq!(resized.cell(1, 0), Some(Cell::Single('r')));
    assert_eq!(resized.cell(1, 1), Some(Cell::Blank));
    Ok(())
}

#[test]
fn repeat_graphic_writes_the_final_margin_cell_when_autowrap_is_disabled() -> Result<(), GridError> {
    let mut grid = RenditionGrid::new(4, 2, 0)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"abcx\x1b[?7l\rZ\x1b[32m\x1b[65535b");
    let green = Rendition { foreground: Color::Indexed(2), ..Rendition::default() };
    assert_eq!(grid.cursor(), Cursor { row: 0, column: 3 });
    assert_eq!(grid.cell(0, 3), Some(Cell::Single('Z')));
    assert_eq!(grid.cell_rendition(0, 3), Some(green));
    assert_eq!(grid.cell(1, 0), Some(Cell::Blank));

    feed.advance(&mut grid, "\r文\x1b[4G\x1b[65535b".as_bytes());
    assert_eq!(grid.cursor(), Cursor { row: 0, column: 3 });
    assert_eq!(grid.cell(0, 3), Some(Cell::Single('Z')));
    assert_eq!(grid.cell(1, 0), Some(Cell::Blank));
    Ok(())
}

#[test]
fn repeat_graphic_preserves_a_wrap_style_scrolled_into_history() -> Result<(), GridError> {
    let mut grid = RenditionGrid::new(5, 4, 1)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, "\x1b[44m\x1b[2K\x1b[mabcd文\r\n\x1b[41m\x1b[2K\x1b[mefgh文".as_bytes());
    let mut wider = grid.resized(6, 4)?;

    // Two wide-glyph scrolls recycle the spare slot and the blue line's slot.
    // The red line moves into history with its dormant padding style.
    feed.advance(&mut wider, "\x1b[4;5H文\x1b[4b".as_bytes());
    assert_eq!(wider.history_len(), 1);
    assert_eq!(wider.history_cell(0, 0), Some(Cell::Single('e')));

    let restored = wider.resized(5, 8)?;
    let red = Rendition { background: Color::Indexed(1), ..Rendition::default() };
    assert_eq!(restored.cell(0, 4), Some(Cell::Blank));
    assert_eq!(restored.cell_rendition(0, 4), Some(red));
    assert_eq!(restored.cell(1, 0), Some(Cell::Wide('文')));
    Ok(())
}

#[test]
fn repeat_graphic_scrolling_matches_literal_output_after_reflow() -> Result<(), GridError> {
    let mut grid = RenditionGrid::new(6, 8, 4)?;
    let mut feed = TerminalFeed::new();
    feed.advance(&mut grid, b"abcdefghijklmnopqrstuvxyzABCDEFGHIJKLMNOPQRSTUVWXYZ\x1b[3;2H\x1b7");
    let mut literal = grid.resized(5, 7)?;
    let mut repeated = grid.resized(5, 7)?;
    for grid in [&mut literal, &mut repeated] {
        feed.advance(grid, "\x1b[2;6r\x1b[6;4H文\x1b[34;45m".as_bytes());
        grid.clear_row_damage();
    }
    let mut literal_feed = TerminalFeed::new();
    let mut repeat_feed = TerminalFeed::new();
    literal_feed.advance(&mut literal, "文".repeat(35).as_bytes());
    repeat_feed.advance(&mut repeated, b"\x1b[65535b");

    assert_eq!(repeated.cursor(), literal.cursor());
    assert!(repeated.changed_rows().eq(literal.changed_rows()));
    for row in 0..literal.rows() {
        assert_eq!(repeated.row_id(row), literal.row_id(row));
        assert_eq!(repeated.row_wrap_column(row), literal.row_wrap_column(row));
        for column in 0..literal.columns() {
            assert_eq!(repeated.cell(row, column), literal.cell(row, column));
            assert_eq!(repeated.cell_rendition(row, column), literal.cell_rendition(row, column));
        }
    }
    assert_eq!(repeated.history_len(), literal.history_len());
    for row in 0..literal.history_len() {
        assert_eq!(repeated.history_row_id(row), literal.history_row_id(row));
    }

    let mut literal = literal.resized(6, 8)?;
    let mut repeated = repeated.resized(6, 8)?;
    literal_feed.advance(&mut literal, b"\x1b8");
    repeat_feed.advance(&mut repeated, b"\x1b8");
    assert_eq!(repeated.cursor(), literal.cursor());
    Ok(())
}
