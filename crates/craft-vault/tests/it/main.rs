//! Integration tests: several devices sharing one log, signed heads, the outbox, per-item keys and
//! sync scopes, secrets and the user's presence, merging an item's versions, checkpoints, deletes
//! and tombstones, and the hostile-input sweep of every decoder.

#[cfg(test)]
mod checkpoints;
#[cfg(test)]
mod heads;
#[cfg(test)]
mod hostile;
#[cfg(test)]
mod items;
#[cfg(test)]
mod log;
#[cfg(test)]
mod merge;
#[cfg(test)]
mod outbox;
#[cfg(test)]
mod secrets;
#[cfg(test)]
mod support;
