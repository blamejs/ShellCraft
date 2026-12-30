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

/// How switching between the primary and alternate buffers affects their contents and cursor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScreenSwitch {
    Preserve,
    ClearOnLeave,
    SaveCursorAndClear,
}

/// Cursor travel and configuration for the terminal's tab stops.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TabControl {
    Forward(u16),
    Backward(u16),
    SetStop,
    ClearStop,
    ClearAll,
    Reset,
}

/// Display actions that do not print a character or request a response.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScreenControl {
    Move(CursorMove),
    EraseDisplay(EraseRange),
    EraseLine(EraseRange),
    EraseHistory,
    /// Set zero-based scrolling margins. With no bottom, use the last row.
    SetMargins {
        top: u16,
        bottom: Option<u16>,
    },
    /// Select margin-relative or absolute row coordinates.
    SetOriginMode(bool),
    /// Select whether output wraps at the right margin.
    SetAutoWrap(bool),
    /// Move up one line, scrolling down at the top margin.
    ReverseIndex,
    SaveCursor,
    RestoreCursor,
    SwitchScreen {
        alternate: bool,
        mode: ScreenSwitch,
    },
    InsertCells(u16),
    DeleteCells(u16),
    EraseCells(u16),
    InsertLines(u16),
    DeleteLines(u16),
    ScrollUp(u16),
    ScrollDown(u16),
    Tabs(TabControl),
    /// Start with a clean display and restore the terminal's initial screen state.
    HardReset,
    /// Display the DEC screen alignment pattern.
    ScreenAlignment,
    /// Restore terminal modes without clearing the display.
    SoftReset,
}

pub(super) fn decode(params: &vte::Params, action: char) -> Option<ScreenControl> {
    if !matches!(action, '@'..='M' | 'P' | 'S' | 'T' | 'X' | 'Z' | '^' | '`' | 'a' | 'd'..='g' | 'r' | 's' | 'u') {
        return None;
    }
    let mut groups = params.iter();
    let first = number(groups.next())?;
    let second = groups.next();
    if matches!(action, 'H' | 'f' | 'r') {
        if groups.next().is_some() {
            return None;
        }
        let second = number(second)?;
        return Some(if action == 'r' {
            ScreenControl::SetMargins { top: first.saturating_sub(1), bottom: second.checked_sub(1) }
        } else {
            ScreenControl::Move(CursorMove::Position { row: Some(first.saturating_sub(1)), column: Some(second.saturating_sub(1)) })
        });
    }
    if second.is_some() {
        return None;
    }
    let edit_count = first.max(1);
    let count = i32::from(edit_count);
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
        '@' => return Some(ScreenControl::InsertCells(edit_count)),
        'P' => return Some(ScreenControl::DeleteCells(edit_count)),
        'X' => return Some(ScreenControl::EraseCells(edit_count)),
        'L' => return Some(ScreenControl::InsertLines(edit_count)),
        'M' => return Some(ScreenControl::DeleteLines(edit_count)),
        'S' => return Some(ScreenControl::ScrollUp(edit_count)),
        'T' | '^' => return Some(ScreenControl::ScrollDown(edit_count)),
        'I' => return Some(ScreenControl::Tabs(TabControl::Forward(edit_count))),
        'Z' => return Some(ScreenControl::Tabs(TabControl::Backward(edit_count))),
        'g' if first == 0 => return Some(ScreenControl::Tabs(TabControl::ClearStop)),
        'g' if first == 3 => return Some(ScreenControl::Tabs(TabControl::ClearAll)),
        's' if first == 0 => return Some(ScreenControl::SaveCursor),
        'u' if first == 0 => return Some(ScreenControl::RestoreCursor),
        _ => return None,
    }))
}

pub(super) fn decode_private(group: &[u16], enabled: bool) -> Option<ScreenControl> {
    let mode = match group {
        [6] => return Some(ScreenControl::SetOriginMode(enabled)),
        [7] => return Some(ScreenControl::SetAutoWrap(enabled)),
        [47] => ScreenSwitch::Preserve,
        [1047] => ScreenSwitch::ClearOnLeave,
        [1048] if enabled => return Some(ScreenControl::SaveCursor),
        [1048] => return Some(ScreenControl::RestoreCursor),
        [1049] => ScreenSwitch::SaveCursorAndClear,
        _ => return None,
    };
    Some(ScreenControl::SwitchScreen { alternate: enabled, mode })
}

pub(super) fn repeat_count(params: &vte::Params) -> Option<u16> {
    let mut groups = params.iter();
    let count = number(groups.next())?.max(1);
    groups.next().is_none().then_some(count)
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
