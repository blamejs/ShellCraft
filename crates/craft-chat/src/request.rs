//! [`Request`]: one model call in provider-neutral terms.
//!
//! An adapter encodes a request for its provider's wire format. Every call carries the whole
//! conversation, so the same request can go to any account of the provider, and only the
//! credential handle differs.

use crate::credential::CredentialHandle;

/// One model call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// The provider's id for the model.
    pub model: String,
    /// The system prompt, in blocks so that a cache breakpoint can sit between two of them.
    pub system: Vec<SystemBlock>,
    /// The conversation so far, oldest first.
    pub messages: Vec<Message>,
    /// The tools the model may call.
    pub tools: Vec<ToolDef>,
    /// Limits and settings for the reply.
    pub options: Options,
    /// A key derived from the conversation, which adapters send where the provider uses one to
    /// route calls of one conversation to the same prompt cache.
    pub session: SessionKey,
    /// The credential the call is sent with.
    pub credential: CredentialHandle,
}

/// Whether the provider is asked to cache the prompt up to and including a block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CacheHint {
    /// No cache breakpoint.
    #[default]
    None,
    /// A cache breakpoint after this block.
    Breakpoint,
}

/// One block of the system prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemBlock {
    /// The text.
    pub text: String,
    /// The cache hint for the prompt up to this block.
    pub cache: CacheHint,
}

/// Who wrote a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    /// The user, or the tool results sent on the user's side.
    User,
    /// The model.
    Assistant,
}

/// One message of the conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// Who wrote it.
    pub role: Role,
    /// Its parts, in order.
    pub parts: Vec<Part>,
    /// The cache hint for the prompt up to this message.
    pub cache: CacheHint,
}

/// One part of a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    /// Text.
    Text(String),
    /// An image or a document.
    File(FileRef),
    /// A tool call the model made.
    ToolCall {
        /// The call's id, which its result names.
        id: String,
        /// The tool's name.
        name: String,
        /// The arguments, as JSON text.
        arguments: String,
    },
    /// The result of a tool call.
    ToolResult {
        /// The id of the call this answers.
        call_id: String,
        /// The result text.
        content: String,
        /// True when the tool failed and `content` describes the failure.
        is_error: bool,
    },
    /// A reasoning block that the provider requires back unchanged.
    Opaque(Opaque),
}

/// What a file part holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileKind {
    /// An image.
    Image,
    /// A document, such as a PDF.
    Document,
}

/// Where a file part's bytes come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileSource {
    /// A file already uploaded to the provider, by the provider's id. Each account has its own
    /// uploads, so the id is valid only for the account that uploaded it.
    Uploaded(String),
    /// The bytes, sent inside the request.
    Inline(Vec<u8>),
}

/// An image or document in a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRef {
    /// Whether it is an image or a document.
    pub kind: FileKind,
    /// Its media type, such as `image/png`.
    pub media_type: String,
    /// Where its bytes come from.
    pub source: FileSource,
}

/// A reasoning block kept byte for byte, as the provider sent it, so that it can be sent back
/// unchanged. It is tagged with the provider and the account that produced it, because a
/// provider accepts such a block only from the same provider, and some only from the same
/// account.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Opaque {
    provider: String,
    account: String,
    data: Vec<u8>,
}

impl Opaque {
    /// The block `data` from `provider`, produced on `account`.
    pub fn new(provider: impl Into<String>, account: impl Into<String>, data: Vec<u8>) -> Self {
        Self { provider: provider.into(), account: account.into(), data }
    }

    /// The provider that produced the block.
    pub fn provider(&self) -> &str {
        &self.provider
    }

    /// The account that produced the block.
    pub fn account(&self) -> &str {
        &self.account
    }

    /// The block's bytes, as the provider sent them.
    pub fn data(&self) -> &[u8] {
        &self.data
    }
}

/// How much reasoning the model is asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Effort {
    /// Little reasoning.
    Low,
    /// The provider's middle setting.
    Medium,
    /// Much reasoning.
    High,
}

/// Whether the model reasons before it replies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Thinking {
    /// The adapter's usual setting for the model.
    #[default]
    Default,
    /// No reasoning before the reply for this call. The adapter sends the setting that turns
    /// reasoning off on the request's model. On a model whose lowest setting turns off only the
    /// reasoning before the reply, the model may still reason between tool calls. The adapter
    /// fails the call with [`CallError::Invalid`](crate::CallError::Invalid) before it is sent
    /// when it knows of no such setting for that model.
    Off,
}

/// Limits and settings for the reply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Options {
    /// The most output tokens, when the caller sets a limit.
    pub max_output: Option<u32>,
    /// The reasoning effort, when the caller sets one.
    pub effort: Option<Effort>,
    /// Whether the model reasons for this call.
    pub thinking: Thinking,
}

/// A tool the model may call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolDef {
    /// Its name.
    pub name: String,
    /// What it does, for the model.
    pub description: String,
    /// The JSON schema of its arguments, as JSON text.
    pub schema: String,
}

/// A key derived from the conversation id. It carries no secret.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SessionKey(String);

impl SessionKey {
    /// The key `value`.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The key as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
