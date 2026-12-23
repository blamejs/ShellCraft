//! Integration tests for `craft-chat-anthropic`.

// `cfg(test)` lets the helpers outside `#[test]` functions unwrap, as tests may (clippy.toml).
#[cfg(test)]
mod contract;
#[cfg(test)]
mod encode;
#[cfg(test)]
mod files;
#[cfg(test)]
mod hostile;
#[cfg(test)]
mod refusal;
#[cfg(test)]
mod support;
#[cfg(test)]
mod transport;
