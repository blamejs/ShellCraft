use crate::GridError;

const ROWS_PER_WORD: usize = u64::BITS as usize;

/// A preallocated set of visible screen rows. A full redraw supersedes sparse damage.
pub(crate) struct RowDamage {
    words: Vec<u64>,
    all: bool,
    current: bool,
}

impl RowDamage {
    pub(crate) fn new(rows: usize) -> Result<Self, GridError> {
        let word_count = rows.div_ceil(ROWS_PER_WORD);
        let mut words = Vec::new();
        words.try_reserve_exact(word_count).map_err(|_| GridError::OutOfMemory)?;
        words.resize(word_count, 0);
        Ok(Self { words, all: true, current: false })
    }

    pub(crate) fn mark_current(&mut self) {
        self.current = true;
    }

    pub(crate) fn mark_row(&mut self, row: usize) {
        if !self.all {
            self.words[row / ROWS_PER_WORD] |= 1 << (row % ROWS_PER_WORD);
        }
    }

    /// Flushes the current row's mark before the cursor moves to another row.
    pub(crate) fn leave_row(&mut self, row: usize) {
        if self.current && !self.all {
            self.words[row / ROWS_PER_WORD] |= 1 << (row % ROWS_PER_WORD);
        }
        self.current = false;
    }

    pub(crate) fn mark_all(&mut self) {
        self.all = true;
        self.current = false;
    }

    pub(crate) fn clear(&mut self) {
        self.words.fill(0);
        self.all = false;
        self.current = false;
    }

    pub(crate) fn rows(&self, row_count: usize, current_row: usize) -> impl Iterator<Item = usize> + '_ {
        let (full_count, words): (_, &[u64]) = if self.all { (row_count, &[]) } else { (0, self.words.as_slice()) };
        let current_word = current_row / ROWS_PER_WORD;
        let current_bit = u64::from(self.current) << (current_row % ROWS_PER_WORD);
        let sparse = words.iter().copied().enumerate().flat_map(move |(word_index, mut bits)| {
            if word_index == current_word {
                bits |= current_bit;
            }
            std::iter::from_fn(move || {
                if bits == 0 {
                    return None;
                }
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                Some(word_index * ROWS_PER_WORD + bit)
            })
        });
        (0..full_count).chain(sparse)
    }
}
