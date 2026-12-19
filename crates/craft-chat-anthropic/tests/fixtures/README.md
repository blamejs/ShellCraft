# Contract fixtures

These files are written by hand for this crate's tests. Each follows the shapes the provider's
public documentation describes, with its own ids, text and numbers. None was recorded from a live
call.

| File | What it is | Shape from |
|------|------------|------------|
| `text.sse` | A text reply with usage, a `ping`, and the `end_turn` stop | https://platform.claude.com/docs/en/build-with-claude/streaming |
| `tools.sse` | A `thinking` block with its signature, text, and a `tool_use` block whose input arrives in `input_json_delta` pieces | https://platform.claude.com/docs/en/build-with-claude/streaming, https://platform.claude.com/docs/en/build-with-claude/thinking |
| `redacted.sse` | A `redacted_thinking` block that arrives whole, then text, and the `max_tokens` stop | https://platform.claude.com/docs/en/build-with-claude/thinking |
| `error.sse` | An `overloaded_error` event after the first text | https://platform.claude.com/docs/en/build-with-claude/streaming |
| `unknown.sse` | An event type, a content block type and a delta type this crate does not know, and the `pause_turn` stop | https://platform.claude.com/docs/en/build-with-claude/streaming, https://platform.claude.com/docs/en/api/messages |
| `rate-limit.json` | The body of a 429 `rate_limit_error` | https://platform.claude.com/docs/en/api/errors |
| `spend-cap.json` | The body of a 429 with the `enforced_spend_limit_reached` code | https://platform.claude.com/docs/en/api/errors |
| `file-gone.json` | The body of a 404 for a file id the workspace does not have | https://platform.claude.com/docs/en/build-with-claude/files |
| `uploaded.json` | The file object of an upload's reply, with an expiry | https://platform.claude.com/docs/en/build-with-claude/files, https://platform.claude.com/docs/en/api/files/upload |
| `deleted.json` | The reply to a delete | https://platform.claude.com/docs/en/api/files/delete |
| `invalid.json` | The body of a 400 `invalid_request_error` | https://platform.claude.com/docs/en/api/errors |
| `overloaded.json` | The body of a 529 `overloaded_error` | https://platform.claude.com/docs/en/api/errors |

License: MIT OR Apache-2.0, like the crate.
