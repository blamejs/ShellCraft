//! Integration tests: several devices sharing one log, signed heads, the outbox, and the
//! hostile-input sweep of every decoder.

#[cfg(test)]
mod heads;
#[cfg(test)]
mod hostile;
#[cfg(test)]
mod log;
#[cfg(test)]
mod outbox;
#[cfg(test)]
mod support;
