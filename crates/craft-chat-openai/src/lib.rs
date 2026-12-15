//! The OpenAI Responses API wire format for `craft-chat`.
//!
//! [`OpenAiWire`] implements [`craft_chat::WireFormat`]: it encodes a [`craft_chat::Request`] as a
//! streamed Responses API call, decodes the reply's server-sent events into
//! [`craft_chat::Event`]s, turns a refused call into a [`craft_chat::CallError`], and reads the
//! rate-limit headers into [`craft_chat::Reading`]s. It does no I/O; `craft-chat`'s `http`
//! transport sends the bytes.
//!
//! Its defaults follow the requirements for calls made with a ChatGPT plan sign-in
//! (https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations): every call
//! sets `store: false` and `stream: true` and carries the whole conversation in `input`, the
//! system prompt goes in a developer message, the tools are grouped in one namespace, and
//! `max_output_tokens` is not sent. [`OpenAiWire::without_tool_namespace`] and
//! [`OpenAiWire::with_output_limit`] change the last two for routes that accept top-level tools
//! and an output limit.
//!
//! The format follows the provider's public documentation:
//!
//! | Part | Page |
//! |------|------|
//! | Endpoint, token and the requirements of a plan sign-in | https://developers.openai.com/siwc/token-sharing-open-source/models-and-inference, https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations |
//! | Request body and input items | https://developers.openai.com/api/reference/resources/responses/methods/create |
//! | Streamed events | https://developers.openai.com/api/reference/resources/responses/streaming-events, https://developers.openai.com/api/docs/guides/streaming-responses |
//! | Reasoning items, `encrypted_content` and assistant `phase` | https://developers.openai.com/api/docs/guides/reasoning, https://developers.openai.com/api/docs/guides/conversation-state |
//! | Function tools and namespaces | https://developers.openai.com/api/docs/guides/function-calling |
//! | Cache breakpoints, `prompt_cache_key` and cached-token counts | https://developers.openai.com/api/docs/guides/prompt-caching |
//! | Images and files | https://developers.openai.com/api/docs/guides/images-vision, https://developers.openai.com/api/docs/guides/file-inputs |
//! | Error statuses, types and codes | https://developers.openai.com/api/docs/guides/error-codes, https://developers.openai.com/siwc/token-sharing-open-source/errors-and-recovery |
//! | Rate-limit headers and `Retry-After` | https://developers.openai.com/api/docs/guides/rate-limits |
//!
//! | Module | What it does |
//! |--------|--------------|
//! | [`encode`] | The request body and headers |
//! | [`decode`] | [`StreamDecoder`](craft_chat::StreamDecoder) for the streamed events |
//! | [`refusal`] | Refused calls and rate-limit readings |
//!
//! # Cost
//!
//! Every call carries the whole conversation, so encoding is linear in its size. The encoder
//! appends to the caller's buffer, copies text once while escaping it, writes inline files as
//! base64 straight into the buffer, and checks tool arguments, schemas and kept output items as
//! JSON without building a tree. Decoding parses each event's JSON once and keeps nothing between
//! events but the kind of each open output item; a kept item is copied once, from its `done`
//! event.

pub mod decode;
pub mod encode;
pub mod refusal;

use craft_chat::{CallError, Head, Reading, Request, Response, StreamDecoder, Token, WireFormat};

pub use decode::OpenAiDecoder;

/// The path of the Responses API.
pub const RESPONSES_PATH: &str = "/v1/responses";

/// The namespace the tools are grouped in by default. The name is this crate's own.
pub const TOOL_NAMESPACE: &str = "tools";

/// The description of the default tool namespace, shown to the model. The text is this crate's
/// own.
pub const TOOL_NAMESPACE_DESCRIPTION: &str = "Tools that the client runs on the user's behalf.";

/// The models to which a request with [`craft_chat::Thinking::Off`] sends `reasoning: {"effort":
/// "none"}`, which [`OpenAiWire::new`] uses by default. Each is a model whose page lists `none`
/// among the values `reasoning.effort` supports, by its model id and by its dated snapshot where
/// the page lists one: GPT-6.1 Terra, GPT-6 Sol, GPT-6 Luna, GPT-5.6 Sol, GPT-5.6 Terra,
/// GPT-5.6 Luna, GPT-5.5, GPT-5.4, GPT-5.4 mini, GPT-5.2, and the deprecated GPT-5.4 nano and
/// GPT-5.1 (https://developers.openai.com/api/docs/models/all). The list also holds the `gpt-5.6`
/// alias, which sends requests to GPT-5.6 Sol
/// (https://developers.openai.com/api/docs/models/gpt-5.6-sol). GPT-6.2 Astra and GPT-6.2 Sol
/// reject `none`, and GPT-6.1 Sol and GPT-6 Astra do not support it
/// (https://developers.openai.com/api/docs/guides/reasoning). GPT-5.5 Pro, GPT-5.4 Pro and
/// GPT-5.2 Pro support nothing below `medium`, GPT-5 pro supports only `high`, GPT-5.3-Codex
/// supports nothing below `low` and GPT-5 supports nothing below `minimal`. None of these is
/// listed.
pub const THINKING_OFF_MODELS: [&str; 19] = [
    "gpt-6.1-terra",
    "gpt-6-sol",
    "gpt-6-luna",
    "gpt-5.6",
    "gpt-5.6-sol",
    "gpt-5.6-terra",
    "gpt-5.6-luna",
    "gpt-5.5",
    "gpt-5.5-2026-04-23",
    "gpt-5.4",
    "gpt-5.4-2026-03-05",
    "gpt-5.4-mini",
    "gpt-5.4-mini-2026-03-17",
    "gpt-5.4-nano",
    "gpt-5.4-nano-2026-03-17",
    "gpt-5.2",
    "gpt-5.2-2025-12-11",
    "gpt-5.1",
    "gpt-5.1-2025-11-13",
];

/// The OpenAI Responses API, as one provider's [`WireFormat`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenAiWire {
    provider: String,
    namespace: Option<(String, String)>,
    strict_tools: bool,
    output_limit: bool,
    cache_breakpoints: bool,
    thinking_off: Vec<String>,
}

impl OpenAiWire {
    /// The wire format for the provider `provider`, the id that tags the output items it keeps.
    /// A kept item is sent back only to a provider with the same id.
    pub fn new(provider: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            namespace: Some((TOOL_NAMESPACE.to_owned(), TOOL_NAMESPACE_DESCRIPTION.to_owned())),
            strict_tools: false,
            output_limit: false,
            cache_breakpoints: true,
            thinking_off: THINKING_OFF_MODELS.iter().map(|&model| model.to_owned()).collect(),
        }
    }

    /// The same format with the tools grouped in the namespace `name`, described to the model as
    /// `description`.
    #[must_use]
    pub fn with_tool_namespace(mut self, name: impl Into<String>, description: impl Into<String>) -> Self {
        self.namespace = Some((name.into(), description.into()));
        self
    }

    /// The same format with the tools sent at the top level of `tools`, outside any namespace.
    #[must_use]
    pub fn without_tool_namespace(mut self) -> Self {
        self.namespace = None;
        self
    }

    /// The same format, sending `strict: true` for every function tool instead of `strict: false`.
    /// Each tool schema must then meet the API's strict mode requirements: every property listed
    /// in `required` and `additionalProperties: false` on every object
    /// (https://developers.openai.com/api/docs/guides/function-calling).
    #[must_use]
    pub fn with_strict_tools(mut self) -> Self {
        self.strict_tools = true;
        self
    }

    /// The same format sending a request's output limit as `max_output_tokens`. A ChatGPT plan
    /// sign-in refuses the field, so by default the limit is not sent.
    #[must_use]
    pub fn with_output_limit(mut self) -> Self {
        self.output_limit = true;
        self
    }

    /// The same format without explicit cache breakpoints, for models that do not accept them.
    /// The provider then places its own.
    #[must_use]
    pub fn without_cache_breakpoints(mut self) -> Self {
        self.cache_breakpoints = false;
        self
    }

    /// The same format, sending `reasoning: {"effort": "none"}` for a request that turns
    /// reasoning off to the models `models` instead of [`THINKING_OFF_MODELS`]. A model id
    /// matches only when it is equal, so a provider that sends its own names for these models,
    /// such as deployment names, lists them here. A request that turns reasoning off for any
    /// other model fails before it is sent; with an empty list every such request fails.
    #[must_use]
    pub fn with_thinking_off_models<I>(mut self, models: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<String>,
    {
        self.thinking_off = models.into_iter().map(Into::into).collect();
        self
    }

    /// The provider id.
    pub fn provider(&self) -> &str {
        &self.provider
    }

    /// The namespace the tools are grouped in, with its description, or `None` when they are
    /// sent at the top level.
    pub fn tool_namespace(&self) -> Option<(&str, &str)> {
        self.namespace.as_ref().map(|(name, description)| (name.as_str(), description.as_str()))
    }

    /// Whether function tools are sent with `strict: true`.
    pub fn strict_tools(&self) -> bool {
        self.strict_tools
    }

    /// Whether a request's output limit is sent.
    pub fn sends_output_limit(&self) -> bool {
        self.output_limit
    }

    /// Whether cache hints are sent as explicit breakpoints.
    pub fn sends_cache_breakpoints(&self) -> bool {
        self.cache_breakpoints
    }

    /// The models whose reasoning a request can turn off.
    pub fn thinking_off_models(&self) -> &[String] {
        &self.thinking_off
    }
}

impl WireFormat for OpenAiWire {
    fn encode(&self, request: &Request, body: &mut Vec<u8>) -> Result<Head, CallError> {
        encode::encode(self, request, body)
    }

    /// Sends the token as `Authorization: Bearer <token>`, as the API asks for an API key and for
    /// the access token of a ChatGPT plan sign-in.
    fn authorize(&self, token: &Token, head: &mut Head) {
        head.headers.push(("authorization".into(), format!("Bearer {}", token.expose())));
    }

    fn decoder(&self) -> Box<dyn StreamDecoder> {
        Box::new(OpenAiDecoder::new(self.provider.clone()))
    }

    fn classify(&self, response: &Response<'_>) -> CallError {
        refusal::classify(response)
    }

    fn readings(&self, response: &Response<'_>) -> Vec<Reading> {
        refusal::readings(response)
    }
}
