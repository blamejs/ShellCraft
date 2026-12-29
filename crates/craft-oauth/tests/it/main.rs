//! Integration tests for `craft-oauth`.

// `cfg(test)` lets the helpers outside `#[test]` functions unwrap, as tests may (clippy.toml).
#[cfg(test)]
mod device;
#[cfg(test)]
mod flow;
#[cfg(test)]
mod hostile;
#[cfg(test)]
mod https;
#[cfg(test)]
mod loopback;
#[cfg(test)]
mod support;
#[cfg(test)]
mod token;
