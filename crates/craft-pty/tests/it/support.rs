use std::path::Path;

use craft_pty::{Child, FALLBACK_SHELL, Output, PtyLoop, Spawn};

pub fn helper() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_craft-pty-helper"))
}

/// Starts `script` in the platform's fallback shell on a new PTY with a loop over it.
pub fn sh(script: &str) -> (PtyLoop, Child) {
    start(Spawn::new(FALLBACK_SHELL).arg("-c").arg(script))
}

pub fn start(spawn: Spawn) -> (PtyLoop, Child) {
    let (pty, child) = spawn.spawn(helper()).unwrap();
    (PtyLoop::new(pty, 64 * 1024).unwrap(), child)
}

/// Runs turns, waiting as long as it takes, until the output holds `needle` or the PTY closes.
/// Returns everything read.
pub fn read_until(lp: &mut PtyLoop, needle: &[u8]) -> Vec<u8> {
    let mut seen = Vec::new();
    let mut buf = [0u8; 4096];
    while !contains(&seen, needle) {
        match lp.turn(&mut buf, None).unwrap().output {
            Output::Data(n) => seen.extend_from_slice(&buf[..n]),
            Output::Closed => break,
            Output::None => {}
        }
    }
    seen
}

/// Runs turns until the PTY closes. Returns everything read.
pub fn read_to_close(lp: &mut PtyLoop) -> Vec<u8> {
    let mut seen = Vec::new();
    let mut buf = [0u8; 4096];
    while !lp.is_closed() {
        if let Output::Data(n) = lp.turn(&mut buf, None).unwrap().output {
            seen.extend_from_slice(&buf[..n]);
        }
    }
    seen
}

pub fn contains(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}
