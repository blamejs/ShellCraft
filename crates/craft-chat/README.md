# craft-chat

`craft-chat` is a provider-neutral model for chat calls to hosted language models, with an HTTP
transport for them behind a feature. It holds the types that provider adapters, an accounts layer
and a user interface share:

- `TokenUsage`: the input, cache-read, cache-write, output and reasoning tokens of one call.
- `MeterId` and `Shape`: one limit a provider counts calls against, either a fixed window that
  resets at a time or a bucket that refills continuously.
- `Left` and `Shown`: what is left of a meter, in basis points from 0 to 10,000, and the whole
  percent shown for it. Every conversion rounds toward less left.
- `Reading`: one report of a meter's state: the value as reported, what is left, the reset time
  and its basis, the provider's status, the server time of the reading, and its source.
- `ServerTime`: a time on the provider's clock. `ServerTime::from_http_date` reads it from a header
  such as `Date` or `Retry-After`, in the three forms of RFC 9110 and as an RFC 5322 mail date.
- `CallError` and `Limit`: why a call failed. `Limited` (brief, lasting or unattributed, with the
  meters, the reset time and the retry delay), `Unauthorized`, `FileGone` and `Transport` arrive
  before any output; `BrokeAfterOutput` and `Invalid` are not sent again.
- `Request`: one call: the model, system blocks, messages (text, images and documents, tool calls,
  tool results and opaque reasoning blocks), tool definitions, options (the output limit, the
  effort, and `Thinking::Off` to turn off reasoning before the reply for one call), cache hints,
  a session key and the handle of the credential it is sent with. A request never holds a token.
- `Event` and `StopReason`: one piece of a streamed reply: text, the start, arguments and end of a
  tool call, an opaque reasoning block kept byte for byte with the provider and account that
  produced it, usage, a limit reading, and the stop.
- `CredentialHandle`, `Token` and `CredentialSource`: the transport asks the source for the
  handle's token right before it sends the call. A `Token` does not show its value in `Debug`
  output.
- `SseDecoder`: server-sent events from bytes as they arrive, split anywhere, with a size limit
  for each line and each event.
- `WireFormat` and `StreamDecoder`: what a provider adapter does, with no I/O: encode a request,
  add the credential headers, decode the stream into events, and turn a refused call into a
  `CallError`.
- `Provider` and `EventStream`: send a call and read its reply. Dropping the stream cancels the
  call.
- `Method` and `Form`: a request that is not a streamed call, such as a file upload or delete. A
  `Form` is a `multipart/form-data` body of text fields and one file part, described by the file's
  name, media type and length; `Form::frame` writes the bytes before and after the file for one
  boundary. The form never holds the file's bytes.

Without features it does no I/O, holds no credential and no `unsafe`, and builds for
`wasm32-unknown-unknown`. `Reading`, `TokenUsage`, `MeterId`, `Left` and the enums they use
serialize with `serde`; a deserialized `Reading` computes what is left from the reported value
and ignores a stored copy.

## Features

`http` adds `http::HttpTransport` and `http::HttpProvider`, which send each call on its own
HTTP/1.1 connection with `hyper` on a Tokio runtime, over TLS from `rustls` with its `aws-lc-rs`
cryptography and the `webpki-roots` certificates (`http::TlsConnector`). In TLS 1.3 it offers the
server the post-quantum key exchange `X25519MLKEM768` first, then the classical ones. Each call
runs as a task on the runtime the transport was given. Its events wait for the caller in a queue of
256; when the queue is full, the task stops reading the socket. The call fails with a timeout when
the connection takes more than 10 seconds, when no event arrives within 120 seconds of sending, or
when the connection is silent for 90 seconds after the first event. The clocks run only while the
task waits on the socket, so a caller that stops reading for a while does not make the call time
out. Every limit is in `http::Limits`.

`http::HttpTransport::send` sends one other request, such as an upload, on its own connection and
returns the whole reply, up to 64 KiB. A form gets a new random boundary, and its file is read
from the caller's reader in pieces of 64 KiB as the connection takes them. The request fails
when the file holds fewer or more bytes than the form states. While the request is written, it
times out only when 90 seconds pass with none of it taken; after that, the reply must start
within 120 seconds. A 2xx reply that arrives before the whole request has been written to the
connection is returned only once it has been. A reply that is not 2xx goes to the wire format's
`classify` with at most `Limits::max_error_body` bytes of its body, and the request does not wait
for more than that.

`testing` adds the `scripted` module for tests: `ScriptedServer`, a provider server that answers
each call with the next reply of its script (a stream of events that finishes, drops the
connection or stalls; a refusal with any status, headers and body; or no head at all) over
in-memory connections; `ScriptedWire`, a small wire format for such scripts; and
`StaticCredentials`, which hands out fixed tokens and counts how often it was asked.

## Benchmarks

`cargo bench -p craft-chat` prints the throughput of `SseDecoder` on 4 KiB chunks and the cost per
event of a reply streamed through `HttpTransport` from the scripted server, and the throughput of a
32 MiB form sent with `HttpTransport::send`.

## Fuzzing

`fuzz/` holds the fuzz targets `http_date`, `reading` and `sse`. Run one with
`cargo fuzz run <target>` from this folder, with a nightly toolchain.

## License

MIT OR Apache-2.0.
