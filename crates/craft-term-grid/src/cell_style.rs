use std::ops::Range;

use craft_vt::rendition::{Color, Rendition, Underline};

const COLOR_BITS: u32 = 26;
const COLOR_MASK: u32 = (1 << COLOR_BITS) - 1;

/// Three lossless colors with text attributes in their spare high bits.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct CellStyle([u32; 3]);

impl CellStyle {
    pub(super) const DEFAULT: Self = Self([0; 3]);

    pub(super) fn from_rendition(rendition: Rendition) -> Self {
        let underline = match rendition.underline {
            Underline::None => 0,
            Underline::Single => 1,
            Underline::Double => 2,
            Underline::Curly => 3,
            Underline::Dotted => 4,
            Underline::Dashed => 5,
        };
        let flags = u32::from(rendition.bold)
            | (u32::from(rendition.faint) << 1)
            | (u32::from(rendition.italic) << 2)
            | (u32::from(rendition.blink) << 3)
            | (u32::from(rendition.inverse) << 4)
            | (u32::from(rendition.hidden) << 5);
        Self([
            encode_color(rendition.foreground) | (flags << COLOR_BITS),
            encode_color(rendition.background) | ((underline | (u32::from(rendition.strikethrough) << 3)) << COLOR_BITS),
            encode_color(rendition.underline_color),
        ])
    }

    pub(super) fn rendition(self) -> Rendition {
        let [foreground, background, underline_color] = self.0;
        let flags = foreground >> COLOR_BITS;
        let decoration = background >> COLOR_BITS;
        let underline = match decoration & 7 {
            1 => Underline::Single,
            2 => Underline::Double,
            3 => Underline::Curly,
            4 => Underline::Dotted,
            5 => Underline::Dashed,
            _ => Underline::None,
        };
        Rendition {
            foreground: decode_color(foreground & COLOR_MASK),
            background: decode_color(background & COLOR_MASK),
            underline_color: decode_color(underline_color),
            underline,
            bold: flags & 1 != 0,
            faint: flags & 2 != 0,
            italic: flags & 4 != 0,
            blink: flags & 8 != 0,
            inverse: flags & 16 != 0,
            hidden: flags & 32 != 0,
            strikethrough: decoration & 8 != 0,
        }
    }

    pub(super) fn erased(self) -> Self {
        Self([0, self.0[1] & COLOR_MASK, 0])
    }
}

fn encode_color(color: Color) -> u32 {
    match color {
        Color::Default => 0,
        Color::Indexed(index) => (1 << 24) | u32::from(index),
        Color::Rgb([r, g, b]) => (2 << 24) | u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16),
    }
}

fn decode_color(color: u32) -> Color {
    match color >> 24 {
        1 => Color::Indexed(color as u8),
        2 => Color::Rgb([color as u8, (color >> 8) as u8, (color >> 16) as u8]),
        _ => Color::Default,
    }
}

/// Most colored rows can store their rendition as a single span without touching the dense arena.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum StyleRow {
    #[default]
    Default,
    Span {
        start: u32,
        end: u32,
        style: CellStyle,
    },
    Separated {
        start: u32,
        gap_start: u32,
        gap_end: u32,
        end: u32,
        style: CellStyle,
    },
    Dense(u32),
}

impl StyleRow {
    fn span(start: u32, end: u32, style: CellStyle) -> Self {
        if style == CellStyle::DEFAULT { Self::Default } else { Self::Span { start, end, style } }
    }

    /// Returns a compact update when the result still has at most one non-default span.
    fn overwrite(self, range: Range<u32>, replacement: CellStyle) -> Option<Self> {
        let Self::Span { start, end, style } = self else {
            return (self == Self::Default).then(|| Self::span(range.start, range.end, replacement));
        };
        if style == replacement && range.start <= end && range.end >= start {
            return Some(Self::span(start.min(range.start), end.max(range.end), style));
        }
        if range.start <= start && range.end >= end {
            return Some(Self::span(range.start, range.end, replacement));
        }
        if replacement == CellStyle::DEFAULT {
            if range.start >= end || range.end <= start {
                return Some(self);
            }
            if range.start <= start {
                return Some(Self::span(range.end, end, style));
            }
            if range.end >= end {
                return Some(Self::span(start, range.start, style));
            }
        }
        None
    }
}

#[derive(Clone, Copy)]
pub(super) enum RowStyle<'a> {
    Default,
    Span { start: usize, end: usize, style: CellStyle },
    Separated { start: usize, gap_start: usize, gap_end: usize, end: usize, style: CellStyle },
    Dense(&'a [CellStyle]),
}

impl<'a> RowStyle<'a> {
    pub(super) fn cell(self, column: usize) -> CellStyle {
        match self {
            Self::Span { start, end, style } if (start..end).contains(&column) => style,
            Self::Separated { start, gap_start, gap_end, end, style } if (start..gap_start).contains(&column) || (gap_end..end).contains(&column) => {
                style
            }
            Self::Dense(styles) => styles[column],
            _ => CellStyle::DEFAULT,
        }
    }

    pub(super) fn used(self) -> usize {
        match self {
            Self::Default => 0,
            Self::Span { end, .. } | Self::Separated { end, .. } => end,
            Self::Dense(styles) => styles.iter().rposition(|&style| style != CellStyle::DEFAULT).map_or(0, |column| column + 1),
        }
    }

    pub(super) fn runs(self) -> impl Iterator<Item = (Range<usize>, CellStyle)> + 'a {
        let mut column = 0;
        std::iter::from_fn(move || match self {
            Self::Default => None,
            Self::Span { start, end, style } if column < end => {
                column = end;
                Some((start..end, style))
            }
            Self::Span { .. } => None,
            Self::Separated { start, gap_start, style, .. } if column < gap_start => {
                column = gap_start;
                Some((start..gap_start, style))
            }
            Self::Separated { gap_end, end, style, .. } if column < end => {
                column = end;
                Some((gap_end..end, style))
            }
            Self::Separated { .. } => None,
            Self::Dense(styles) => {
                let start = column + styles[column..].iter().position(|&style| style != CellStyle::DEFAULT)?;
                let style = styles[start];
                column = styles[start..].iter().position(|&next| next != style).map_or(styles.len(), |length| start + length);
                Some((start..column, style))
            }
        })
    }
}

#[derive(Default)]
pub(super) struct StylePlane {
    styles: Vec<CellStyle>,
    rows: Vec<StyleRow>,
    free_rows: Vec<usize>,
    wrap_anchors: Vec<WrapAnchor>,
    styled: bool,
}

pub(super) struct WrapAnchor {
    slot: usize,
    pub(super) column: usize,
    pub(super) style: CellStyle,
}

impl StylePlane {
    pub(super) fn new(columns: usize, rows: usize) -> Result<Self, crate::GridError> {
        let mut plane = Self::default();
        plane.styles.try_reserve_exact(columns * rows).map_err(|_| crate::GridError::OutOfMemory)?;
        plane.rows.try_reserve_exact(rows).map_err(|_| crate::GridError::OutOfMemory)?;
        plane.free_rows.try_reserve_exact(rows).map_err(|_| crate::GridError::OutOfMemory)?;
        plane.rows.resize(rows, StyleRow::Default);
        Ok(plane)
    }

    pub(super) fn has_styled_row(&self, slot: usize) -> bool {
        self.rows[slot] != StyleRow::Default || !self.wrap_anchors(slot).is_empty()
    }

    pub(super) fn has_styled_cells(&self) -> bool {
        self.styled
    }

    pub(super) fn wrap_anchors(&self, slot: usize) -> &[WrapAnchor] {
        &self.wrap_anchors[self.wrap_anchor_range(slot)]
    }

    fn wrap_anchor_range(&self, slot: usize) -> Range<usize> {
        let start = self.wrap_anchors.partition_point(|anchor| anchor.slot < slot);
        let end = start + self.wrap_anchors[start..].partition_point(|anchor| anchor.slot == slot);
        start..end
    }

    pub(super) fn forget_wrap_styles_in_slots(&mut self, slots: impl Iterator<Item = usize>) {
        if self.wrap_anchors.is_empty() {
            return;
        }
        // Valid columns are bounded by the grid width. Mark columns only within this
        // method so slot searches stay ordered until all marked anchors are removed.
        let mut first = self.wrap_anchors.len();
        let mut end = 0;
        for slot in slots {
            let range = self.wrap_anchor_range(slot);
            if range.is_empty() {
                continue;
            }
            first = first.min(range.start);
            end = end.max(range.end);
            for anchor in &mut self.wrap_anchors[range] {
                anchor.column = usize::MAX;
            }
        }
        if first < end {
            self.wrap_anchors.extract_if(first..end, |anchor| anchor.column == usize::MAX).for_each(drop);
        }
    }

    pub(super) fn reserve_wrap_styles_from(&mut self, other: &Self) -> Result<(), crate::GridError> {
        self.wrap_anchors.try_reserve_exact(other.wrap_anchors.len()).map_err(|_| crate::GridError::OutOfMemory)
    }

    /// Copies sorted anchors into a cleared row using space reserved during resize.
    pub(super) fn copy_reserved_wrap_styles(&mut self, slot: usize, anchors: &[WrapAnchor]) {
        if anchors.is_empty() {
            return;
        }
        let index = self.wrap_anchors.partition_point(|anchor| anchor.slot < slot);
        debug_assert!(self.wrap_anchors.get(index).is_none_or(|anchor| anchor.slot != slot));
        debug_assert!(self.wrap_anchors.capacity() - self.wrap_anchors.len() >= anchors.len());
        self.wrap_anchors.extend(anchors.iter().map(|anchor| WrapAnchor { slot, column: anchor.column, style: anchor.style }));
        self.wrap_anchors[index..].rotate_right(anchors.len());
        self.styled = true;
    }

    pub(super) fn remember_wrap_style(&mut self, slot: usize, column: usize, style: CellStyle) -> Result<(), crate::GridError> {
        let anchor = WrapAnchor { slot, column, style };
        match self.wrap_anchors.binary_search_by_key(&(slot, column), |anchor| (anchor.slot, anchor.column)) {
            Ok(index) => self.wrap_anchors[index] = anchor,
            Err(index) => {
                self.wrap_anchors.try_reserve(1).map_err(|_| crate::GridError::OutOfMemory)?;
                self.wrap_anchors.insert(index, anchor);
            }
        }
        self.styled = true;
        Ok(())
    }

    pub(super) fn forget_wrap_styles(&mut self, slot: usize, columns: Range<usize>) {
        if self.wrap_anchors.is_empty() {
            return;
        }
        let start = self.wrap_anchors.partition_point(|anchor| (anchor.slot, anchor.column) < (slot, columns.start));
        let end = start + self.wrap_anchors[start..].partition_point(|anchor| (anchor.slot, anchor.column) < (slot, columns.end));
        self.wrap_anchors.drain(start..end);
    }

    pub(super) fn shift_wrap_styles(&mut self, slot: usize, edited: Range<usize>, retained: Range<usize>, destination: usize) {
        if self.wrap_anchors.is_empty() {
            return;
        }
        let start = self.wrap_anchors.partition_point(|anchor| (anchor.slot, anchor.column) < (slot, edited.start));
        let end = start + self.wrap_anchors[start..].partition_point(|anchor| (anchor.slot, anchor.column) < (slot, edited.end));
        // The retained anchors keep their order and move into the edited columns.
        self.wrap_anchors
            .extract_if(start..end, |anchor| {
                if !retained.contains(&anchor.column) {
                    return true;
                }
                anchor.column = destination + (anchor.column - retained.start);
                false
            })
            .for_each(drop);
    }

    pub(super) fn compact_retained_row(&mut self, slot: usize, columns: usize) {
        let StyleRow::Dense(row) = self.rows[slot] else { return };
        let replacement = {
            let mut runs = self.row(slot, columns).runs();
            match (runs.next(), runs.next()) {
                (None, _) => StyleRow::Default,
                (Some((range, style)), None) => StyleRow::span(range.start as u32, range.end as u32, style),
                (Some((first, style)), Some((second, other))) if style == other && runs.next().is_none() => StyleRow::Separated {
                    start: first.start as u32,
                    gap_start: first.end as u32,
                    gap_end: second.start as u32,
                    end: second.end as u32,
                    style,
                },
                _ => return,
            }
        };
        self.rows[slot] = replacement;
        self.free_rows.push(row as usize);
    }

    pub(super) fn row(&self, slot: usize, columns: usize) -> RowStyle<'_> {
        match self.rows.get(slot).copied().unwrap_or_default() {
            StyleRow::Default => RowStyle::Default,
            StyleRow::Span { start, end, style } => RowStyle::Span { start: start as usize, end: end as usize, style },
            StyleRow::Separated { start, gap_start, gap_end, end, style } => {
                RowStyle::Separated { start: start as usize, gap_start: gap_start as usize, gap_end: gap_end as usize, end: end as usize, style }
            }
            StyleRow::Dense(row) => {
                let start = row as usize * columns;
                RowStyle::Dense(&self.styles[start..start + columns])
            }
        }
    }

    pub(super) fn paint_style(&mut self, slot: usize, columns: usize, range: Range<usize>, style: CellStyle) {
        self.forget_wrap_styles(slot, range.clone());
        let previous = self.rows[slot];
        if let Some(row) = previous.overwrite(range.start as u32..range.end as u32, style) {
            self.styled |= row != StyleRow::Default;
            self.rows[slot] = row;
        } else {
            self.row_styles_mut(slot, columns)[range].fill(style);
        }
    }

    pub(super) fn erase_style(&mut self, slot: usize, columns: usize, range: Range<usize>, style: CellStyle) -> bool {
        self.forget_wrap_styles(slot, range.clone());
        let previous = self.rows[slot];
        if let Some(row) = previous.overwrite(range.start as u32..range.end as u32, style) {
            self.styled |= row != StyleRow::Default;
            self.rows[slot] = row;
            return row != previous;
        }

        let erased = &mut self.row_styles_mut(slot, columns)[range];
        let changed = erased.iter().any(|&cell| cell != style);
        if changed {
            erased.fill(style);
        }
        changed
    }

    pub(super) fn style_for_change(&mut self, slot: usize, columns: usize, needed: bool) -> Option<&mut [CellStyle]> {
        (needed || self.rows[slot] != StyleRow::Default).then(|| self.row_styles_mut(slot, columns))
    }

    pub(super) fn row_styles_mut(&mut self, slot: usize, columns: usize) -> &mut [CellStyle] {
        let row = match self.rows[slot] {
            StyleRow::Dense(row) => row as usize,
            previous => self.allocate_style_row(slot, columns, previous),
        };
        let start = row * columns;
        &mut self.styles[start..start + columns]
    }

    fn allocate_style_row(&mut self, slot: usize, columns: usize, previous: StyleRow) -> usize {
        let row = if let Some(row) = self.free_rows.pop() {
            let start = row * columns;
            self.styles[start..start + columns].fill(CellStyle::DEFAULT);
            row
        } else {
            // Capacity for a style row per glyph row was reserved at construction.
            let row = self.styles.len() / columns;
            self.styles.resize(self.styles.len() + columns, CellStyle::DEFAULT);
            row
        };
        let row_start = row * columns;
        match previous {
            StyleRow::Span { start, end, style } => self.styles[row_start + start as usize..row_start + end as usize].fill(style),
            StyleRow::Separated { start, gap_start, gap_end, end, style } => {
                self.styles[row_start + start as usize..row_start + gap_start as usize].fill(style);
                self.styles[row_start + gap_end as usize..row_start + end as usize].fill(style);
            }
            StyleRow::Default | StyleRow::Dense(_) => {}
        }
        self.styled = true;
        self.rows[slot] = StyleRow::Dense(row as u32);
        row
    }

    pub(super) fn clear_row_style(&mut self, slot: usize, columns: usize, fill: CellStyle) -> bool {
        self.forget_wrap_styles(slot, 0..columns);
        let replacement = StyleRow::span(0, columns as u32, fill);
        let previous = std::mem::replace(&mut self.rows[slot], replacement);
        if let StyleRow::Dense(row) = previous {
            self.free_rows.push(row as usize);
        }
        self.styled |= replacement != StyleRow::Default;
        previous != replacement
    }

    pub(super) fn clear(&mut self, columns: usize, fill: CellStyle) {
        self.wrap_anchors.clear();
        self.free_rows.clear();
        self.styles.clear();
        let initial = StyleRow::span(0, columns as u32, fill);
        self.rows.fill(initial);
        self.styled = initial != StyleRow::Default;
    }

    pub(super) fn clear_rows(&mut self) {
        self.wrap_anchors.clear();
        self.free_rows.clear();
        self.styles.clear();
        self.rows.clear();
        self.styled = false;
    }
}
