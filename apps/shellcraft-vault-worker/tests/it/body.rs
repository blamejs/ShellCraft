//! A body is read up to its bound and no further.

use std::cell::Cell;
use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures_core::Stream;
use shellcraft_vault_worker::body::{BodyError, read_capped};

/// Chunks handed out one per poll, counting the polls.
struct Chunks<'a> {
    chunks: VecDeque<Result<Vec<u8>, &'static str>>,
    polls: &'a Cell<usize>,
}

impl Stream for Chunks<'_> {
    type Item = Result<Vec<u8>, &'static str>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.polls.set(self.polls.get() + 1);
        Poll::Ready(self.chunks.pop_front())
    }
}

fn read(chunks: Vec<Result<Vec<u8>, &'static str>>, max: usize) -> (Result<Vec<u8>, BodyError<&'static str>>, usize) {
    let polls = Cell::new(0);
    let result = crate::support::block_on(read_capped(Chunks { chunks: chunks.into(), polls: &polls }, max));
    (result, polls.get())
}

#[test]
fn chunks_within_the_bound_are_joined() {
    assert_eq!(read(vec![Ok(b"ab".to_vec()), Ok(Vec::new()), Ok(b"cd".to_vec())], 4).0, Ok(b"abcd".to_vec()));
    assert_eq!(read(Vec::new(), 4).0, Ok(Vec::new()));
}

#[test]
fn the_chunk_that_passes_the_bound_stops_the_read() {
    let (result, polls) = read(vec![Ok(b"abc".to_vec()), Ok(b"de".to_vec()), Ok(b"never read".to_vec())], 4);
    assert_eq!(result, Err(BodyError::TooLarge));
    assert_eq!(polls, 2, "no chunk after the one over the bound is read");
}

#[test]
fn a_read_error_is_passed_on() {
    assert_eq!(read(vec![Ok(b"a".to_vec()), Err("reset")], 4).0, Err(BodyError::Read("reset")));
}
