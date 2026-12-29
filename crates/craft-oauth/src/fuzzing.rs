//! Entry points for the targets in `fuzz/`. These functions are only available for fuzzing.

/// Checks whether the listener would accept the path, without opening a socket.
pub fn accepts_loopback_path(path: &str) -> bool {
    crate::loopback::is_canonical_path(path)
}
