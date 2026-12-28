//! The entry point of the fuzz targets in `fuzz/` (feature `fuzzing`). Not a stable interface.

/// Checks the line splitter and the capped buffer on `data`: the first byte picks the line limit
/// and the cap, the second the size of the reads, and the rest is the stream. Returns the first
/// rule the output breaks.
pub fn check_lines(data: &[u8]) -> Result<(), String> {
    crate::capture::check(data)
}
