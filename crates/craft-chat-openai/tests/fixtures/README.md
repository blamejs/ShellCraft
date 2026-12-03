# Contract fixtures

These files are written by hand for this crate's tests. Each follows the shapes the provider's
public documentation describes, with its own ids, text and numbers. None was recorded from a live
call.

| File | What it is | Shape from |
|------|------------|------------|
| `text.sse` | A text reply split over two deltas, with the events that repeat it, and usage with cached tokens | https://developers.openai.com/api/reference/resources/responses/streaming-events |
| `tools.sse` | A reasoning item with a summary and `encrypted_content`, a `commentary` message, and a namespaced `function_call` whose arguments arrive in two deltas | https://developers.openai.com/api/reference/resources/responses/streaming-events, https://developers.openai.com/api/docs/guides/reasoning, https://developers.openai.com/api/docs/guides/function-calling |
| `refusal.sse` | A message that holds a refusal | https://developers.openai.com/api/reference/resources/responses/streaming-events |
| `incomplete.sse` | Text, then `response.incomplete` for `max_output_tokens` | https://developers.openai.com/api/reference/resources/responses/streaming-events, https://developers.openai.com/api/docs/guides/reasoning |
| `failed.sse` | `response.failed` with the plan usage-limit code | https://developers.openai.com/siwc/token-sharing-open-source/models-and-inference, https://developers.openai.com/siwc/token-sharing-open-source/errors-and-recovery |
| `error.sse` | An `error` event after the first text | https://developers.openai.com/api/reference/resources/responses/streaming-events |
| `unknown.sse` | An event type this crate does not know, a hosted tool item and its events, and an annotation event | https://developers.openai.com/api/reference/resources/responses/streaming-events |
| `rate-limit.json` | The body of a 429 `slow_down` | https://developers.openai.com/api/docs/guides/rate-limits |
| `usage-limit.json` | The body of a 429 with the plan usage-limit code | https://developers.openai.com/siwc/token-sharing-open-source/errors-and-recovery |
| `spend-limit.json` | The body of a 429 `project_spend_limit_exceeded` | https://developers.openai.com/api/docs/guides/error-codes |
| `unsupported.json` | The body of a 400 with the plan's unsupported-capability code and the parameter it names | https://developers.openai.com/siwc/token-sharing-open-source/errors-and-recovery |
| `admission.json` | A `{"detail": ...}` body sent before a request starts | https://developers.openai.com/siwc/token-sharing-open-source/errors-and-recovery |
| `file-gone.json` | The body of a 404 that names a file id; the error object follows the error-code page, and the message is this crate's own | https://developers.openai.com/api/docs/guides/error-codes |
| `overloaded.json` | The body of a 503 `server_is_overloaded` | https://developers.openai.com/api/docs/guides/error-codes |

License: MIT OR Apache-2.0, like the crate.
