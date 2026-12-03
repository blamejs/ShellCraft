//! Reading a request body with a bound on its length.

use std::future::poll_fn;
use std::pin::pin;

use futures_core::Stream;

/// Why a body could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyError<E> {
    /// The body is longer than the bound.
    TooLarge,
    /// Reading a chunk failed.
    Read(E),
}

/// Reads the chunks of `stream` into one buffer, and stops with [`BodyError::TooLarge`] at the
/// first chunk that takes the total past `max` bytes, without keeping that chunk. A request with
/// no `Content-Length`, or a wrong one, therefore never holds more than `max` bytes plus one chunk.
pub async fn read_capped<S, E>(stream: S, max: usize) -> Result<Vec<u8>, BodyError<E>>
where
    S: Stream<Item = Result<Vec<u8>, E>>,
{
    let mut stream = pin!(stream);
    let mut body = Vec::new();
    while let Some(chunk) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
        let chunk = chunk.map_err(BodyError::Read)?;
        if chunk.len() > max - body.len() {
            return Err(BodyError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}
