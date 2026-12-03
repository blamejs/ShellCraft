# craft-chat

`craft-chat` is a provider-neutral model for chat calls to hosted language models. It holds the
types that provider adapters, an accounts layer and a user interface share:

- `TokenUsage`: the input, cache-read, cache-write, output and reasoning tokens of one call.
- `MeterId` and `Shape`: one limit a provider counts calls against, either a fixed window that
  resets at a time or a bucket that refills continuously.
- `Left` and `Shown`: what is left of a meter, in basis points from 0 to 10,000, and the whole
  percent shown for it. Every conversion rounds toward less left.
- `Reading`: one report of a meter's state: the value as reported, what is left, the reset time
  and its basis, the provider's status, the server time of the reading, and its source.
- `CallError` and `Limit`: why a call failed. `Limited` (brief, lasting or unattributed, with the
  meters, the reset time and the retry delay), `Unauthorized`, `FileGone` and `Transport` arrive
  before any output; `BrokeAfterOutput` and `Invalid` are not sent again.

It does no I/O, holds no credential and no `unsafe`, and builds for `wasm32-unknown-unknown`.
`Reading`, `TokenUsage`, `MeterId`, `Left` and the enums they use serialize with `serde`; a
deserialized `Reading` computes what is left from the reported value and ignores a stored copy.

Requests, the event stream, the provider trait and the HTTP transport are not in this crate yet.

## License

MIT OR Apache-2.0.
