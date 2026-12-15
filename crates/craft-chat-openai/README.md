# craft-chat-openai

`craft-chat-openai` is the OpenAI Responses API wire format for `craft-chat`. `OpenAiWire`
implements `craft-chat`'s `WireFormat` trait and does no I/O; `craft-chat`'s `http` transport
sends the bytes and reads the reply.

- `encode`: a `craft_chat::Request` as a streamed call to `/v1/responses` with `store` set to
  `false`: the system blocks as one developer message, user messages with text, images and files
  (inline as data URLs or by file id), assistant text, function calls and their outputs, kept
  output items sent back as they arrived, tools in one namespace by default, explicit cache
  breakpoints, the prompt cache key and the reasoning effort. Function tools default to
  `strict: false` to preserve optional parameters. Use `with_strict_tools` to send `strict: true`
  for every function when all tool schemas meet the API's strict schema requirements. The output
  limit is sent only after `with_output_limit`.
  A request with `Thinking::Off` sends `reasoning: {"effort": "none"}` in place of its effort to
  the models whose pages list `none`: GPT-6.1 Terra, GPT-6 Sol, GPT-6 Luna, GPT-5.6 Sol, Terra and
  Luna, GPT-5.5, GPT-5.4, GPT-5.4 mini, GPT-5.2, and the deprecated GPT-5.4 nano and GPT-5.1, by
  model id and dated snapshot, and to the `gpt-5.6` alias of GPT-5.6 Sol. For any other model,
  including GPT-6.2 Astra, GPT-6.2 Sol, GPT-6.1 Sol and GPT-6 Astra, the request fails before it
  is sent.
  `with_thinking_off_models` replaces that list.
- `authorize`: the token as `Authorization: Bearer <token>`.
- `decoder`: the streamed events as `craft_chat::Event`s. Text, refusal text and function call
  arguments are passed on as they arrive. `reasoning` items, and assistant messages that carry a
  `phase`, are kept whole, as the `response.output_item.done` event carries them, and sent back
  byte for byte in the next request. Unknown events and items are skipped.
- `classify`: a refused call as a `craft_chat::CallError`, from its status, its `Retry-After`
  header (seconds, or an HTTP date measured from the `date` header) and its error body.
- `readings`: the `x-ratelimit-*` headers as bucket readings, taken at the response's `date`.

The format follows the provider's public documentation: the Responses API reference and its
streaming events, function calling, conversation state, reasoning, prompt caching, file and image
inputs, error codes, rate limits, and the pages on signing in with a ChatGPT plan, each cited by
URL in the crate docs. The contract fixtures in `tests/fixtures/` are written by hand from those
pages; `tests/fixtures/README.md` lists the page behind each one.

Values that are this crate's own: 60 seconds as the longest `Retry-After` of a brief limit, 2
seconds for a `slow_down` 429 without `Retry-After`, 10 minutes before an account is tried again
after a quota, usage, billing or spend limit or a 429 with no other sign, the namespace name `tools`, and a
file id holding a digit or a capital letter after `file-`. A decoded reply holds at most 64 open
output items and 16 MiB per kept item.

It holds no `unsafe` and builds for `wasm32-unknown-unknown`.

## Benchmarks

`cargo bench -p craft-chat-openai` prints the time to encode a conversation of about 900 KB of
JSON into a reused buffer, and the cost per event of decoding a stream of text deltas.

## Fuzzing

`fuzz/` holds the fuzz targets `stream` (the streamed events, split anywhere) and `refusal` (the
status, headers and body of a refused call). Run one with `cargo fuzz run <target>` from this
folder, with a nightly toolchain.

## License

MIT OR Apache-2.0.
