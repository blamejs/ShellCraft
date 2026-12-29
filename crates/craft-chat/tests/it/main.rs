//! Integration tests for `craft-chat`.

// `cfg(test)` lets the helpers outside `#[test]` functions unwrap, as tests may (clippy.toml).
#[cfg(test)]
mod error;
#[cfg(test)]
mod form;
#[cfg(test)]
mod hostile;
#[cfg(test)]
mod left;
#[cfg(test)]
mod meter;
#[cfg(test)]
mod reading;
#[cfg(test)]
mod send;
#[cfg(test)]
mod sse;
#[cfg(test)]
mod time;
#[cfg(test)]
mod transport;
