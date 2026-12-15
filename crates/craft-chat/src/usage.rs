//! [`TokenUsage`]: the tokens one call used, as the provider counted them.

use serde::{Deserialize, Serialize};

/// The tokens one call used, as the provider reported them. A count the provider did not report
/// is 0.
///
/// `reasoning` is reported beside `output`. Some providers count reasoning tokens inside their
/// output count as well, so the two are not added together here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct TokenUsage {
    /// Input tokens that were neither read from nor written to the prompt cache.
    pub input: u64,
    /// Input tokens read from the prompt cache.
    pub cache_read: u64,
    /// Input tokens written to the prompt cache.
    pub cache_write: u64,
    /// Output tokens.
    pub output: u64,
    /// Reasoning tokens.
    pub reasoning: u64,
}

impl TokenUsage {
    /// Every input token: uncached, read from the cache and written to it. Saturates at
    /// `u64::MAX`.
    pub fn input_total(self) -> u64 {
        self.input.saturating_add(self.cache_read).saturating_add(self.cache_write)
    }

    /// The sum of two calls' usage, field by field. Each field saturates at `u64::MAX`.
    #[must_use]
    pub fn saturating_add(self, other: Self) -> Self {
        Self {
            input: self.input.saturating_add(other.input),
            cache_read: self.cache_read.saturating_add(other.cache_read),
            cache_write: self.cache_write.saturating_add(other.cache_write),
            output: self.output.saturating_add(other.output),
            reasoning: self.reasoning.saturating_add(other.reasoning),
        }
    }
}
