use craft_vt::TabControl;

use crate::{GridError, TerminalGrid};

const WORD_BITS: usize = u64::BITS as usize;
const DEFAULT_STEP: usize = 8;
const DEFAULT_STOPS: u64 = 0x0101_0101_0101_0101;

pub(super) struct TabStops {
    words: Vec<u64>,
    defaults: bool,
    new_word: u64,
}

impl TabStops {
    pub(super) fn new(columns: usize) -> Result<Self, GridError> {
        let count = columns.div_ceil(WORD_BITS);
        let mut words = Vec::new();
        words.try_reserve_exact(count).map_err(|_| GridError::OutOfMemory)?;
        words.resize(count, DEFAULT_STOPS);
        Ok(Self { words, defaults: true, new_word: DEFAULT_STOPS })
    }

    pub(super) fn resized(&self, columns: usize) -> Result<Self, GridError> {
        let count = columns.div_ceil(WORD_BITS).max(self.words.len());
        let mut words = Vec::new();
        words.try_reserve_exact(count).map_err(|_| GridError::OutOfMemory)?;
        words.extend_from_slice(&self.words);
        words.resize(count, self.new_word);
        Ok(Self { words, defaults: self.defaults, new_word: self.new_word })
    }

    fn set(&mut self, column: usize, enabled: bool) {
        let word = &mut self.words[column / WORD_BITS];
        let bit = 1 << (column % WORD_BITS);
        let previous = *word;
        *word = if enabled { previous | bit } else { previous & !bit };
        self.defaults &= previous == *word;
    }

    fn clear_all(&mut self) {
        self.words.fill(0);
        self.defaults = false;
        self.new_word = 0;
    }

    fn reset(&mut self) {
        self.words.fill(DEFAULT_STOPS);
        self.defaults = true;
        self.new_word = DEFAULT_STOPS;
    }

    #[inline]
    pub(super) fn next(&self, column: usize, last: usize) -> usize {
        if self.defaults {
            ((column / DEFAULT_STEP + 1) * DEFAULT_STEP).min(last)
        } else if column == last {
            last
        } else {
            self.next_after(column).unwrap_or(last).min(last)
        }
    }

    pub(super) fn travel(&self, mut column: usize, count: usize, last: usize, forward: bool) -> usize {
        if self.defaults {
            return if forward {
                ((column / DEFAULT_STEP + count) * DEFAULT_STEP).min(last)
            } else {
                let next = column.div_ceil(DEFAULT_STEP);
                next.saturating_sub(count) * DEFAULT_STEP
            };
        }
        let edge = if forward { last } else { 0 };
        for _ in 0..count {
            if column == edge {
                break;
            }
            column = if forward { self.next_after(column).unwrap_or(last).min(last) } else { self.previous_before(column).unwrap_or(0) };
        }
        column
    }

    fn next_after(&self, column: usize) -> Option<usize> {
        let next = column + 1;
        let index = next / WORD_BITS;
        let first = self.words[index] & (u64::MAX << (next % WORD_BITS));
        if first != 0 {
            return Some(index * WORD_BITS + first.trailing_zeros() as usize);
        }
        self.words[index + 1..]
            .iter()
            .enumerate()
            .find_map(|(offset, &word)| (word != 0).then(|| (index + 1 + offset) * WORD_BITS + word.trailing_zeros() as usize))
    }

    fn previous_before(&self, column: usize) -> Option<usize> {
        let previous = column - 1;
        let index = previous / WORD_BITS;
        let first = self.words[index] & (u64::MAX >> (WORD_BITS - 1 - previous % WORD_BITS));
        if first != 0 {
            return Some((index + 1) * WORD_BITS - 1 - first.leading_zeros() as usize);
        }
        self.words[..index]
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, &word)| (word != 0).then(|| (index + 1) * WORD_BITS - 1 - word.leading_zeros() as usize))
    }
}

impl<const RENDITION: bool> TerminalGrid<RENDITION> {
    #[cold]
    #[inline(never)]
    pub(super) fn apply_tab_control(&mut self, control: TabControl) {
        match control {
            TabControl::Forward(count) => self.move_by_tabs(count, true),
            TabControl::Backward(count) => self.move_by_tabs(count, false),
            TabControl::SetStop => self.tab_stops.set(self.cursor.column, true),
            TabControl::ClearStop => self.tab_stops.set(self.cursor.column, false),
            TabControl::ClearAll => self.tab_stops.clear_all(),
            TabControl::Reset => self.tab_stops.reset(),
        }
    }

    fn move_by_tabs(&mut self, count: u16, forward: bool) {
        let column = self.tab_stops.travel(self.cursor.column, usize::from(count.max(1)), self.columns - 1, forward);
        // Like HT, a programmable tab preserves a pending wrap for the next glyph.
        let pending_wrap = self.pending_wrap;
        self.set_cursor(self.cursor.row, column);
        self.pending_wrap = pending_wrap;
    }
}
