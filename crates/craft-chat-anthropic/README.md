# craft-chat-anthropic

`craft-chat-anthropic` is the Anthropic Messages API wire format for `craft-chat`. `AnthropicWire`
implements `craft-chat`'s `WireFormat` trait and does no I/O; `craft-chat`'s `http` transport
sends the bytes and reads the reply.

- `encode`: a `craft_chat::Request` as a streamed call to `/v1/messages`, with the
  `anthropic-version` header, system and message content blocks, tools, cache breakpoints,
  inline and uploaded files (an inline `text/plain` document as its text), the output limit
  and the effort. Claude Opus 4.8, Opus 4.7, Opus 4.6 and Sonnet 4.6 think only when asked, so
  requests for them carry
  `thinking: {"type": "adaptive"}`; `with_adaptive_thinking_models` replaces that list. A request
  with `Thinking::Off` carries what turns thinking off on its model: no field on those four and
  on Opus 4.5 and Haiku 4.5 (by dated id or alias), `{"type": "disabled"}` on Haiku 5.5, Opus 5
  and Sonnet 5, and `{"type": "between_tools"}` on Sonnet 5.5, which turns off thinking before
  the reply while the model still writes progress notes between tool calls. For any other model,
  Opus 5.5 and the Fable and Mythos models included, it fails before it is sent.
  `with_thinking_off_models` replaces that list.
- `authorize`: the token as `Authorization: Bearer <token>`, and the workspace set with
  `with_workspace` as `anthropic-workspace-id`, which a Developer API key scoped to the
  organization needs.
- `decoder`: the streamed events as `craft_chat::Event`s. Text and tool call deltas are passed on
  as they arrive; `thinking` and `redacted_thinking` blocks are kept whole and sent back byte for
  byte in the next request. Unknown events, blocks and deltas are skipped.
- `classify`: a refused call as a `craft_chat::CallError`, from its status, its `retry-after` and
  `x-should-retry` headers and its error body.
- `readings`: the `anthropic-ratelimit-*` headers as bucket readings, taken at the response's
  `date`.
- `files`: uploads and deletes through the Files API. `upload_file` gives the head of
  `POST /v1/files` and the form, with the file in the part named `file` and `expires_in_seconds`
  when an expiry is set, and checks the documented limits before anything is sent: at most
  500,000,000 bytes, a file name of 1 to 255 characters without `<>:"|?*\/` or control characters
  U+0000 to U+001F, and an expiry from 3,600 to 7,776,000 seconds. `delete_file` gives the head of
  `DELETE /v1/files/{file_id}`, with the id percent-encoded. `uploaded` reads the file object of
  the reply, whose `file_ref` names the file by its id in a message, and `deleted` checks a
  delete's reply. `craft-chat`'s `HttpTransport::send` sends both. If an upload returns a transport
  error or a malformed success reply, check its outcome before offering another upload. The
  provider can retain the original file even when the caller never received its ID.

The format follows the provider's public documentation: the API overview, versions, the Messages
API reference, streaming, thinking, prompt caching, files, errors and rate limits, each cited by
URL in the crate docs. The contract fixtures in `tests/fixtures/` are written by hand from those
pages; `tests/fixtures/README.md` lists the page behind each one.

Values that are this crate's own: `max_tokens` of 16,384 for a request without an output limit,
60 seconds as the longest `retry-after` of a brief limit, 10 minutes before an account is tried
again after a 429 without `retry-after` or a spend limit, and a file id holding a digit or a
capital letter after `file_`. The Files API page gives the file limit as 500 MB; this crate reads
it as 500,000,000 bytes. A decoded reply holds at most 64 open content blocks and 16 MiB of
JSON text, escapes included, per reasoning block.

It holds no `unsafe` and builds for `wasm32-unknown-unknown`.

## Benchmarks

`cargo bench -p craft-chat-anthropic` prints the time to encode a conversation of about 900 KB of
JSON into a reused buffer, and the cost per event of decoding a stream of text deltas.

## Fuzzing

`fuzz/` holds the fuzz targets `stream` (the streamed events, split anywhere), `refusal` (the
status, headers and body of a refused call), `files` (the reply to an upload or a delete) and
`media_type` (the media type and bytes of an inline document). Run one with
`cargo fuzz run <target>` from this folder, with a nightly toolchain.

## License

MIT OR Apache-2.0.
