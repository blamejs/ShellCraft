//! CSI cursor and erase controls in the ordinary screen coordinate space.

/// Cursor movement in zero-based viewport coordinates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CursorMove {
    /// Set one or both axes. Omitted axes retain their positions.
    Position { row: Option<u16>, column: Option<u16> },
    /// Move by signed columns.
    Columns(i32),
    /// Move by signed rows, optionally setting the column to zero.
    Rows { count: i32, home_column: bool },
}

/// Which part of a line or display to erase, including the cursor cell.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EraseRange {
    ToEnd,
    FromStart,
    All,
}

/// Display actions that do not print a character or request a response.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScreenControl {
    Move(CursorMove),
    EraseDisplay(EraseRange),
    EraseLine(EraseRange),
    EraseHistory,
}

pub(super) fn decode(params: &vte::Params, action: char) -> Option<ScreenControl> {
    if !matches!(action, 'A'..='H' | 'J' | 'K' | '`' | 'a' | 'd' | 'e' | 'f') {
        return None;
    }
    let mut groups = params.iter();
    let first = number(groups.next())?;
    let second = groups.next();
    if matches!(action, 'H' | 'f') && groups.next().is_none() {
        let row = Some(first.saturating_sub(1));
        let column = Some(number(second)?.saturating_sub(1));
        return Some(ScreenControl::Move(CursorMove::Position { row, column }));
    }
    if second.is_some() {
        return None;
    }
    let count = i32::from(first.max(1));
    let coordinate = Some(first.saturating_sub(1));
    Some(ScreenControl::Move(match action {
        'A' => CursorMove::Rows { count: -count, home_column: false },
        'B' | 'e' => CursorMove::Rows { count, home_column: false },
        'C' | 'a' => CursorMove::Columns(count),
        'D' => CursorMove::Columns(-count),
        'E' => CursorMove::Rows { count, home_column: true },
        'F' => CursorMove::Rows { count: -count, home_column: true },
        'G' | '`' => CursorMove::Position { row: None, column: coordinate },
        'd' => CursorMove::Position { row: coordinate, column: None },
        'J' if first == 3 => return Some(ScreenControl::EraseHistory),
        'J' => return erase_range(first).map(ScreenControl::EraseDisplay),
        'K' => return erase_range(first).map(ScreenControl::EraseLine),
        _ => return None,
    }))
}

fn number(parameter: Option<&[u16]>) -> Option<u16> {
    match parameter {
        None => Some(0),
        Some(&[value]) => Some(value),
        _ => None,
    }
}

fn erase_range(value: u16) -> Option<EraseRange> {
    match value {
        0 => Some(EraseRange::ToEnd),
        1 => Some(EraseRange::FromStart),
        2 => Some(EraseRange::All),
        _ => None,
    }
}
