# craft-term-grid

A resizable terminal screen and bounded scrollback behind the `TerminalModel` trait.
The caller decodes terminal output and sends printable characters, carriage returns, line
feeds, backspaces, tabs, and screen controls to the model. Screen coordinates are zero-based. History is
read oldest first, and each row says whether printing automatically wrapped to the next.

```rust
use craft_term_grid::{Cell, Grid, TerminalModel};

let mut grid = Grid::new(80, 24, 2000)?;
for c in "hello".chars() {
    grid.print(c);
}
assert_eq!(grid.cell(0, 0), Some(Cell::Single('h')));
# Ok::<(), craft_term_grid::GridError>(())
```

## Screen behavior

`TerminalFeed` connects one output stream to a `TerminalModel`. It retains parser state between
reads, so a partial UTF-8 character or escape sequence can finish on the next read. The caller
owns the feed and model and supplies the bytes directly.

Newly exposed rows are blank. Scrolling keeps the last requested number of rows and
discards the oldest when that space is full. Printing in the final column leaves wrapping
pending until the next printable character. Carriage return, line feed, and backspace
cancel the pending wrap. Programs can disable autowrap. Later single-width characters then
replace the last cell, and a wide character that does not fit leaves the row intact.
Tab stops start every eight columns. Programs can set or clear
stops and move forward or backward by a counted number, staying within the viewport.

Cursor controls set positions or move within the visible screen. Erase controls clear an
inclusive range of cells and preserve the cursor position. Erasing either half of a wide
character clears the whole character. Erasing saved lines clears scrollback and preserves
the visible screen. These controls follow the [xterm control-sequence reference](https://invisible-island.net/xterm/ctlseqs/ctlseqs.html).

Scrolling margins limit line feed and reverse index to a region of the viewport. Partial
scrolls leave cells outside the region in place. Origin mode makes cursor addresses and cursor
reports relative to the top margin. The visible cursor remains in viewport coordinates.
The DEC screen alignment command fills the active viewport with E cells using the default
style, restores full-screen margins, and homes the cursor.

Character editing shifts or erases cells within the current line and clears wide characters
cut by an edit boundary. Line editing and explicit scrolling stay within the scrolling
margins. A full-screen upward scroll can preserve rows in primary scrollback.

Fullscreen applications can switch to an alternate screen without discarding the primary
screen's contents or scrollback. The alternate buffer is the size of the viewport and has
no scrollback of its own. A hard reset saves the active screen's visible rows to primary scrollback,
up to the usual limit. It then clears both screens, returns to the primary screen, and restores
the initial modes. Cursor saves are independent for each buffer and restore the position,
origin mode, autowrap mode, and pending wrap. Entering mode 1049 clears the alternate screen while keeping
the cursor in place. A screen switch damages the entire viewport.

A soft reset restores startup wrapping, full-screen margins, absolute cursor coordinates, and the
default rendition. It resets the active buffer's saved cursor to home and keeps the current cursor
position, active screen, visible text, scrollback, and tab stops.

Two-column characters have a leading cell and a trailing spacer. Writing over either half
clears both halves before storing the new character. A two-column character wraps before
printing when only one cell remains. A one-column screen stores it in one cell. The model
drops zero-width characters.

REP repeats the last printed graphic using the current rendition and wrapping rules. The remembered
graphic survives controls and resizing. Each REP action is capped at the current viewport's cell
count, and a grid that has yet to print a graphic ignores it.

Use `RenditionGrid` with the same `TerminalFeed` to keep foreground colors, backgrounds,
and attributes as rows scroll into history or reflow after a resize. Erasing cells fills
them with the active background. Saved cursors restore the active rendition, and callers
can read visible styles as runs of adjacent cells. `Grid` is the text and geometry model.

`Grid::resized` prepares a replacement without changing the live grid. Resizing recombines
soft-wrapped rows into logical lines before laying them out at the new width. The line keeps
its identity while any of its rows remain. Both screen buffers retain their contents, and the
new viewport follows the active cursor. The replacement keeps saved cursor positions and the
autowrap mode. A caller can commit it after the terminal accepts the new dimensions.

## Changed screen rows

`Grid::changed_rows` lists visible rows whose cells or wrapping metadata may have changed.
A new grid and a full-screen scroll report every visible row. A partial scroll reports the
rows in its region and the row just above it when the scroll cuts that row’s soft-wrap link.
Multiple changes to one row coalesce. Read cursor-only moves through `TerminalModel::cursor`.
A frame producer can read the changed rows again until it consumes them and calls
`Grid::clear_row_damage`.

## Threads and cost

The caller owns the model on one thread. The constructor allocates both row rings and
rejects dimensions exceeding the cell limit. Printing changes at most a fixed number of
cells, and scrolling clears one row. The row damage set uses one preallocated bit per visible
row. Writes to the current row share one flag until the cursor changes rows. Marking a row or a
full screen takes constant time. Normal updates and iteration do not allocate, acquire locks,
or perform I/O. Resize allocates replacement buffers before the caller commits the new size.

REP uses the existing cell, rendition, and damage storage without allocating. It performs up to
one viewport's worth of glyph writes and pays the usual row clearing and scroll bookkeeping costs.
For each batch of recycled rows, REP uses a logarithmic lookup per slot. If any wrap anchors
match, it scans from the first through the last marked anchor, preserving the order of survivors,
then shifts the remaining suffix once. Full-screen REP uses one batch per action and looks up
each recycled slot at most once, even if scrolling circles the ring.

`cargo bench -p craft-term-grid --bench grid -- --quick` measures throughput for short
lines, wrapping text, wide characters, and editing controls on a 120 by 50 grid with 2,000
history rows. The benchmark checks allocation counts during updates. The WebAssembly build
uses the same model.

## License

MIT OR Apache-2.0.
