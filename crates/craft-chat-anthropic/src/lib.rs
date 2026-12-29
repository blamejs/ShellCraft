//! The Anthropic Messages API wire format for `craft-chat`.
//!
//! [`AnthropicWire`] implements [`craft_chat::WireFormat`]: it encodes a [`craft_chat::Request`]
//! as a streamed Messages API call, decodes the reply's server-sent events into
//! [`craft_chat::Event`]s, turns a refused call into a [`craft_chat::CallError`], and reads the
//! rate-limit headers into [`craft_chat::Reading`]s. It does no I/O; `craft-chat`'s `http`
//! transport sends the bytes.
//!
//! The format follows the provider's public documentation:
//!
//! | Part | Page |
//! |------|------|
//! | Headers and authentication | https://platform.claude.com/docs/en/api/overview |
//! | API version | https://platform.claude.com/docs/en/api/versioning |
//! | Request body and content blocks | https://platform.claude.com/docs/en/api/messages |
//! | Streamed events | https://platform.claude.com/docs/en/build-with-claude/streaming |
//! | Thinking blocks, their signatures, and how each model's thinking is turned on and off | https://platform.claude.com/docs/en/build-with-claude/thinking |
//! | Effort levels and each model's default | https://platform.claude.com/docs/en/build-with-claude/effort |
//! | Cache breakpoints and usage counts | https://platform.claude.com/docs/en/build-with-claude/prompt-caching |
//! | Uploaded files | https://platform.claude.com/docs/en/build-with-claude/files |
//! | Uploading and deleting files | https://platform.claude.com/docs/en/api/files/upload, https://platform.claude.com/docs/en/api/files/delete |
//! | Error statuses, types and codes | https://platform.claude.com/docs/en/api/errors |
//! | Rate-limit headers and `retry-after` | https://platform.claude.com/docs/en/api/rate-limits |
//!
//! | Module | What it does |
//! |--------|--------------|
//! | [`encode`] | The request body and headers |
//! | [`decode`] | [`StreamDecoder`](craft_chat::StreamDecoder) for the streamed events |
//! | [`refusal`] | Refused calls and rate-limit readings |
//! | [`files`] | Uploading and deleting files, and reading the replies |
//!
//! # Cost
//!
//! Every call carries the whole conversation, so encoding is linear in its size. The encoder
//! appends to the caller's buffer, copies text once while escaping it, writes inline files as
//! base64 straight into the buffer, and checks tool arguments, schemas and reasoning blocks as
//! JSON without building a tree. Decoding parses each event's JSON once and keeps only the text
//! of a reasoning block until the block ends. An upload's form holds only its fields and the
//! file's description; the transport reads the file's bytes as it sends them.

pub mod decode;
pub mod encode;
pub mod files;
pub mod refusal;

use craft_chat::{CallError, Head, Reading, Request, Response, StreamDecoder, Token, WireFormat};

pub use decode::AnthropicDecoder;

/// The path of the Messages API.
pub const MESSAGES_PATH: &str = "/v1/messages";

/// The `anthropic-version` header sent by default.
pub const API_VERSION: &str = "2026-10-21";

/// The `max_tokens` sent when a request sets no output limit. The API requires the field; this
/// value is this crate's own default.
pub const DEFAULT_MAX_OUTPUT: u32 = 16_384;

/// The models that think only when a request sends `thinking: {"type": "adaptive"}`, which
/// [`AnthropicWire::new`] sends them by default: Claude Opus 4.8, Opus 4.7, Opus 4.6 and
/// Sonnet 4.6 (https://platform.claude.com/docs/en/build-with-claude/thinking). Later models
/// think without the field, and earlier ones refuse `adaptive` with a 400 error.
pub const ADAPTIVE_THINKING_MODELS: [&str; 4] = ["claude-opus-4-8", "claude-opus-4-7", "claude-opus-4-6", "claude-sonnet-4-6"];

/// What a request with [`craft_chat::Thinking::Off`] sends to turn thinking off on one model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ThinkingOff {
    /// No `thinking` field: the model does not think without one.
    Omit,
    /// `thinking: {"type": "disabled"}`.
    Disabled,
    /// `thinking: {"type": "between_tools"}`, which turns off thinking before the reply. The
    /// model still writes its progress notes between tool calls.
    BetweenTools,
}

/// The models whose thinking a request can turn off, with the value that does it, by the
/// thinking page's table (https://platform.claude.com/docs/en/build-with-claude/thinking):
/// Claude Sonnet 5.5 refuses `disabled` and takes `between_tools`; Haiku 5.5, Opus 5 and Sonnet 5
/// take `disabled`; Opus 4.5 and Haiku 4.5 do not think without the field, and each is listed by
/// its dated id and by its alias, which resolves to that id
/// (https://platform.claude.com/docs/en/about-claude/models/overview). Haiku 5.5 and Opus 5
/// refuse `disabled` only at `xhigh` or `max` effort, and Sonnet 5.5 refuses `between_tools` only
/// at those levels. [`craft_chat::Effort`] has no value for either level, and none of the three
/// models uses one when no effort is sent
/// (https://platform.claude.com/docs/en/build-with-claude/effort). The models of
/// [`AnthropicWire::adaptive_thinking_models`] do not think without the field either, so they are
/// sent none. Claude Opus 5.5 and the Fable and Mythos models refuse every value that turns
/// thinking off, and are not listed.
pub const THINKING_OFF_MODELS: [(&str, ThinkingOff); 8] = [
    ("claude-sonnet-5-5", ThinkingOff::BetweenTools),
    ("claude-haiku-5-5", ThinkingOff::Disabled),
    ("claude-opus-5", ThinkingOff::Disabled),
    ("claude-sonnet-5", ThinkingOff::Disabled),
    ("claude-opus-4-5-20251101", ThinkingOff::Omit),
    ("claude-opus-4-5", ThinkingOff::Omit),
    ("claude-haiku-4-5-20251001", ThinkingOff::Omit),
    ("claude-haiku-4-5", ThinkingOff::Omit),
];

/// The Anthropic Messages API, as one provider's [`WireFormat`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnthropicWire {
    provider: String,
    version: String,
    default_max_output: u32,
    adaptive_thinking: Vec<String>,
    thinking_off: Vec<(String, ThinkingOff)>,
    workspace: Option<String>,
}

impl AnthropicWire {
    /// The wire format for the provider `provider`, the id that tags the reasoning blocks it
    /// decodes. A reasoning block is sent back only to a provider with the same id.
    pub fn new(provider: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            version: API_VERSION.to_owned(),
            default_max_output: DEFAULT_MAX_OUTPUT,
            adaptive_thinking: ADAPTIVE_THINKING_MODELS.iter().map(|&model| model.to_owned()).collect(),
            thinking_off: THINKING_OFF_MODELS.iter().map(|&(model, off)| (model.to_owned(), off)).collect(),
            workspace: None,
        }
    }

    /// The same format, sending `thinking: {"type": "adaptive"}` to the models `models` instead
    /// of [`ADAPTIVE_THINKING_MODELS`]. A model id matches only when it is equal, so a provider
    /// that sends its own names for these models, such as deployment names, lists them here. An
    /// empty list sends the field to no model.
    #[must_use]
    pub fn with_adaptive_thinking_models<I>(mut self, models: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<String>,
    {
        self.adaptive_thinking = models.into_iter().map(Into::into).collect();
        self
    }

    /// The same format, turning thinking off with the values `models` instead of
    /// [`THINKING_OFF_MODELS`]. A model id matches only when it is equal. The models of
    /// [`adaptive_thinking_models`](Self::adaptive_thinking_models) that are not listed are still
    /// sent no `thinking` field. A request that turns thinking off for any other model fails
    /// before it is sent.
    #[must_use]
    pub fn with_thinking_off_models<I, S>(mut self, models: I) -> Self
    where
        I: IntoIterator<Item = (S, ThinkingOff)>,
        S: Into<String>,
    {
        self.thinking_off = models.into_iter().map(|(model, off)| (model.into(), off)).collect();
        self
    }

    /// The same format with another `anthropic-version` header.
    #[must_use]
    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.version = version.into();
        self
    }

    /// The same format, sending `anthropic-workspace-id: <workspace>` with each credential. The
    /// API requires the header with a Developer API key scoped to the organization, to name the
    /// workspace the request runs in. Without it, no such header is sent.
    #[must_use]
    pub fn with_workspace(mut self, workspace: impl Into<String>) -> Self {
        self.workspace = Some(workspace.into());
        self
    }

    /// The same format with another `max_tokens` for requests that set no output limit.
    #[must_use]
    pub fn with_default_max_output(mut self, max_output: u32) -> Self {
        self.default_max_output = max_output;
        self
    }

    /// The provider id.
    pub fn provider(&self) -> &str {
        &self.provider
    }

    /// The `anthropic-version` header value.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The workspace sent as `anthropic-workspace-id`, when one was set.
    pub fn workspace(&self) -> Option<&str> {
        self.workspace.as_deref()
    }

    /// The `max_tokens` for requests that set no output limit.
    pub fn default_max_output(&self) -> u32 {
        self.default_max_output
    }

    /// The models that are sent `thinking: {"type": "adaptive"}`.
    pub fn adaptive_thinking_models(&self) -> &[String] {
        &self.adaptive_thinking
    }

    /// The models whose thinking a request can turn off, with the value that does it, besides
    /// the [`adaptive_thinking_models`](Self::adaptive_thinking_models).
    pub fn thinking_off_models(&self) -> &[(String, ThinkingOff)] {
        &self.thinking_off
    }

    /// What turns thinking off on `model`, when anything does.
    fn thinking_off(&self, model: &str) -> Option<ThinkingOff> {
        let listed = self.thinking_off.iter().find(|(listed, _)| listed == model).map(|&(_, off)| off);
        listed.or_else(|| self.adaptive_thinking.iter().any(|listed| listed == model).then_some(ThinkingOff::Omit))
    }
}

impl WireFormat for AnthropicWire {
    fn encode(&self, request: &Request, body: &mut Vec<u8>) -> Result<Head, CallError> {
        encode::encode(self, request, body)
    }

    /// Sends the token as `Authorization: Bearer <token>`, which the API accepts for an access
    /// token and for an API key, and the [`workspace`](Self::workspace) as
    /// `anthropic-workspace-id` when one was set.
    fn authorize(&self, token: &Token, head: &mut Head) {
        head.headers.push(("authorization".into(), format!("Bearer {}", token.expose())));
        if let Some(workspace) = &self.workspace {
            head.headers.push(("anthropic-workspace-id".into(), workspace.clone()));
        }
    }

    fn decoder(&self) -> Box<dyn StreamDecoder> {
        Box::new(AnthropicDecoder::new(self.provider.clone()))
    }

    fn classify(&self, response: &Response<'_>) -> CallError {
        refusal::classify(response)
    }

    fn readings(&self, response: &Response<'_>) -> Vec<Reading> {
        refusal::readings(response)
    }
}
