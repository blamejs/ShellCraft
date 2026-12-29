//! [`AnthropicDecoder`]: the streamed events of a Messages API reply.
//!
//! The events follow https://platform.claude.com/docs/en/build-with-claude/streaming. Each
//! event's `data` is a JSON object whose `type` names the event; the SSE event name is not read.
//!
//! | Event | What the decoder yields |
//! |-------|-------------------------|
//! | `message_start` | [`Event::Usage`] from the message's `usage` |
//! | `content_block_start` | [`Event::Text`] for initial text, [`Event::ToolCallStart`] for a `tool_use` block |
//! | `content_block_delta` | [`Event::Text`] for `text_delta`, [`Event::ToolArguments`] for `input_json_delta`; `thinking_delta` and `signature_delta` are kept |
//! | `content_block_stop` | [`Event::ToolCallEnd`] for a tool call, after [`Event::ToolArguments`] with the block's starting `input` when no delta carried more than JSON white space; [`Event::Opaque`] for a `thinking` or `redacted_thinking` block |
//! | `message_delta` | [`Event::Usage`] with the cumulative counts, `output_tokens_details.thinking_tokens` as the reasoning count; the stop reason is kept |
//! | `message_stop` | [`Event::Stop`] |
//! | `ping` | nothing |
//! | `error` | the call's error |
//!
//! A `thinking` block is kept as the JSON object `{"type":"thinking","thinking":...,
//! "signature":...}` built from its deltas, and a `redacted_thinking` block, which arrives
//! whole, as the object the provider sent. Either one is tagged with the provider id and an
//! empty account, which the caller fills in, and goes back unchanged in the next request
//! (https://platform.claude.com/docs/en/build-with-claude/thinking).
//!
//! Events, content block types and delta types the decoder does not know are skipped, as the
//! streaming page asks. A block's `index` is its place in the reply; a delta or stop for an index
//! that is not open, a second start for an open index, and a delta that does not fit its block
//! are faults.
//!
//! # Limits
//!
//! At most [`MAX_OPEN_BLOCKS`] blocks are open at once, and the JSON text kept for a reasoning
//! block, escapes included, is at most [`MAX_REASONING`] bytes. Past either limit the reply fails with [`Fault::Malformed`]. The
//! decoder keeps nothing else between events.

use std::borrow::Cow;

use craft_chat::{CallError, Event, Fault, Limit, Opaque, SseEvent, StopReason, StreamDecoder, TokenUsage};
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::encode::trim_json;

/// The most content blocks open at one time.
pub const MAX_OPEN_BLOCKS: usize = 64;

/// The largest reasoning block kept, in bytes of its JSON text.
pub const MAX_REASONING: usize = 16 << 20;

/// The JSON text of a `thinking` block with empty text and signature.
const THINKING_FRAME: usize = r#"{"type":"thinking","thinking":"","signature":""}"#.len();

/// Decodes the events of one streamed Messages API reply.
#[derive(Debug)]
pub struct AnthropicDecoder {
    provider: String,
    usage: TokenUsage,
    stop: Option<StopReason>,
    open: Vec<(u32, Block)>,
}

/// An open content block. A thinking block's `json` is the length of its JSON text as
/// [`ThinkingOut`] writes it, at most [`MAX_REASONING`]: the block's start and each delta are
/// refused before their text is kept when they would take it past the limit.
#[derive(Debug)]
enum Block {
    Text,
    Tool { input: Option<Cow<'static, str>>, streamed: bool },
    Thinking { thinking: String, signature: String, json: usize },
    Redacted(Box<RawValue>),
    Skipped,
}

impl AnthropicDecoder {
    /// A decoder whose reasoning blocks are tagged with `provider`.
    pub fn new(provider: impl Into<String>) -> Self {
        Self { provider: provider.into(), usage: TokenUsage::default(), stop: None, open: Vec::new() }
    }

    fn block(&mut self, index: u32) -> Result<&mut Block, CallError> {
        self.open.iter_mut().find(|(i, _)| *i == index).map(|(_, block)| block).ok_or(MALFORMED)
    }

    fn start(&mut self, index: u32, content: &RawValue, out: &mut Vec<Event>) -> Result<(), CallError> {
        if self.open.iter().any(|(i, _)| *i == index) || self.open.len() >= MAX_OPEN_BLOCKS {
            return Err(MALFORMED);
        }
        let block: ContentBlock<'_> = serde_json::from_str(content.get()).map_err(|_| MALFORMED)?;
        let block = match block.kind.as_ref() {
            "text" => {
                if let Some(text) = block.text.filter(|t| !t.is_empty()) {
                    out.push(Event::Text(text.into_owned()));
                }
                Block::Text
            }
            "tool_use" => {
                let (Some(id), Some(name)) = (block.id, block.name) else { return Err(MALFORMED) };
                out.push(Event::ToolCallStart { index, id: id.into_owned(), name: name.into_owned() });
                // The block's starting input, `{}` included, stands unless a delta carries JSON.
                let input = block.input.map(|raw| match raw.get().trim() {
                    "{}" => Cow::Borrowed("{}"),
                    input => Cow::Owned(input.to_owned()),
                });
                Block::Tool { input, streamed: false }
            }
            "thinking" => {
                let thinking = block.thinking.unwrap_or_default().into_owned();
                let signature = block.signature.unwrap_or_default().into_owned();
                let json = THINKING_FRAME.saturating_add(json_len(&thinking)).saturating_add(json_len(&signature));
                if json > MAX_REASONING {
                    return Err(MALFORMED);
                }
                Block::Thinking { thinking, signature, json }
            }
            "redacted_thinking" => {
                if content.get().len() > MAX_REASONING {
                    return Err(MALFORMED);
                }
                Block::Redacted(content.to_owned())
            }
            _ => Block::Skipped,
        };
        self.open.push((index, block));
        Ok(())
    }

    fn delta(&mut self, index: u32, delta: &RawValue, out: &mut Vec<Event>) -> Result<(), CallError> {
        let delta: Delta<'_> = serde_json::from_str(delta.get()).map_err(|_| MALFORMED)?;
        let block = self.block(index)?;
        match (delta.kind.as_ref(), block) {
            ("text_delta", Block::Text) => {
                let text = delta.text.ok_or(MALFORMED)?;
                if !text.is_empty() {
                    out.push(Event::Text(text.into_owned()));
                }
            }
            ("input_json_delta", Block::Tool { input, streamed }) => {
                let json = delta.partial_json.ok_or(MALFORMED)?;
                // Empty and blank deltas before the first JSON are dropped and leave the starting input.
                if !*streamed && !trim_json(&json).is_empty() {
                    *streamed = true;
                    *input = None;
                }
                if *streamed && !json.is_empty() {
                    out.push(Event::ToolArguments { index, delta: json.into_owned() });
                }
            }
            ("thinking_delta", Block::Thinking { thinking, json, .. }) => {
                let more = delta.thinking.ok_or(MALFORMED)?;
                *json = json.saturating_add(json_len(&more));
                if *json > MAX_REASONING {
                    return Err(MALFORMED);
                }
                thinking.push_str(&more);
            }
            ("signature_delta", Block::Thinking { signature, json, .. }) => {
                let more = delta.signature.ok_or(MALFORMED)?;
                *json = json.saturating_add(json_len(&more));
                if *json > MAX_REASONING {
                    return Err(MALFORMED);
                }
                signature.push_str(&more);
            }
            (_, Block::Skipped) => {}
            ("text_delta" | "input_json_delta" | "thinking_delta" | "signature_delta", _) => return Err(MALFORMED),
            // A delta type this decoder does not know, such as citations on a text block.
            _ => {}
        }
        Ok(())
    }

    fn stop_block(&mut self, index: u32, out: &mut Vec<Event>) -> Result<(), CallError> {
        let at = self.open.iter().position(|(i, _)| *i == index).ok_or(MALFORMED)?;
        let (_, block) = self.open.swap_remove(at);
        match block {
            Block::Text | Block::Skipped => {}
            Block::Tool { input, streamed } => {
                if let (Some(input), false) = (input, streamed) {
                    out.push(Event::ToolArguments { index, delta: input.into_owned() });
                }
                out.push(Event::ToolCallEnd { index });
            }
            Block::Thinking { thinking, signature, .. } => {
                let data =
                    serde_json::to_vec(&ThinkingOut { kind: "thinking", thinking: &thinking, signature: &signature }).map_err(|_| MALFORMED)?;
                out.push(Event::Opaque(Opaque::new(self.provider.clone(), "", data)));
            }
            Block::Redacted(raw) => {
                out.push(Event::Opaque(Opaque::new(self.provider.clone(), "", raw.get().as_bytes().to_vec())));
            }
        }
        Ok(())
    }

    fn usage(&mut self, usage: &WireUsage) -> Event {
        let set = |field: &mut u64, value: Option<u64>| {
            if let Some(value) = value {
                *field = value;
            }
        };
        set(&mut self.usage.input, usage.input_tokens);
        set(&mut self.usage.cache_write, usage.cache_creation_input_tokens);
        set(&mut self.usage.cache_read, usage.cache_read_input_tokens);
        set(&mut self.usage.output, usage.output_tokens);
        set(&mut self.usage.reasoning, usage.output_tokens_details.as_ref().and_then(|details| details.thinking_tokens));
        Event::Usage(self.usage)
    }
}

const MALFORMED: CallError = CallError::Transport(Fault::Malformed);

/// The length of `text` written as the inside of a JSON string by `serde_json`: `"` and `\` and
/// the control characters with a short escape take two bytes, other control characters take six
/// (`\u00XX`), and every other byte one.
fn json_len(text: &str) -> usize {
    let escapes: usize = text
        .bytes()
        .map(|b| match b {
            b'"' | b'\\' | b'\x08' | b'\x0c' | b'\n' | b'\r' | b'\t' => 1,
            0..=0x1f => 5,
            _ => 0,
        })
        .sum();
    text.len().saturating_add(escapes)
}

impl StreamDecoder for AnthropicDecoder {
    fn decode(&mut self, event: &SseEvent, out: &mut Vec<Event>) -> Result<(), CallError> {
        let frame: Frame<'_> = serde_json::from_str(&event.data).map_err(|_| MALFORMED)?;
        match frame.kind.as_ref() {
            "message_start" => {
                let message: MessageStart = serde_json::from_str(frame.message.ok_or(MALFORMED)?.get()).map_err(|_| MALFORMED)?;
                if let Some(usage) = message.usage {
                    out.push(self.usage(&usage));
                }
            }
            "content_block_start" => self.start(frame.index.ok_or(MALFORMED)?, frame.content_block.ok_or(MALFORMED)?, out)?,
            "content_block_delta" => self.delta(frame.index.ok_or(MALFORMED)?, frame.delta.ok_or(MALFORMED)?, out)?,
            "content_block_stop" => self.stop_block(frame.index.ok_or(MALFORMED)?, out)?,
            "message_delta" => {
                if let Some(delta) = frame.delta {
                    let delta: MessageDelta<'_> = serde_json::from_str(delta.get()).map_err(|_| MALFORMED)?;
                    if let Some(reason) = delta.stop_reason {
                        self.stop = Some(stop_reason(&reason));
                    }
                }
                if let Some(usage) = frame.usage {
                    let usage: WireUsage = serde_json::from_str(usage.get()).map_err(|_| MALFORMED)?;
                    out.push(self.usage(&usage));
                }
            }
            "message_stop" => {
                if !self.open.is_empty() {
                    return Err(MALFORMED);
                }
                out.push(Event::Stop(self.stop.take().ok_or(MALFORMED)?));
            }
            "error" => {
                let error: WireError<'_> = serde_json::from_str(frame.error.ok_or(MALFORMED)?.get()).map_err(|_| MALFORMED)?;
                return Err(stream_error(&error));
            }
            // `ping`, and event types added after this decoder was written.
            _ => {}
        }
        Ok(())
    }
}

/// The stop reasons of https://platform.claude.com/docs/en/api/messages. `stop_sequence` is an
/// ordinary end of the turn; reasons without a [`StopReason`] of their own keep their name.
fn stop_reason(reason: &str) -> StopReason {
    match reason {
        "end_turn" | "stop_sequence" => StopReason::EndTurn,
        "tool_use" => StopReason::ToolUse,
        "max_tokens" => StopReason::MaxOutput,
        "refusal" => StopReason::Refused,
        other => StopReason::Other(other.to_owned()),
    }
}

/// The error for an `error` event. The provider sent it after a 200, so nothing in it ties the
/// failure to the account: a rate limit there marks no account.
fn stream_error(error: &WireError<'_>) -> CallError {
    match error.kind.as_ref() {
        "authentication_error" => CallError::Unauthorized,
        "rate_limit_error" => CallError::Limited(Limit::unattributed(None)),
        "invalid_request_error" | "permission_error" | "not_found_error" | "request_too_large" | "billing_error" => {
            let message = crate::refusal::clean_message(&error.kind, error.message.as_deref().unwrap_or_default());
            CallError::Invalid { status: None, message }
        }
        // `overloaded_error`, `api_error`, `timeout_error` and types added later.
        _ => CallError::Transport(Fault::Provider),
    }
}

#[derive(Deserialize)]
struct Frame<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    index: Option<u32>,
    #[serde(borrow)]
    message: Option<&'a RawValue>,
    #[serde(borrow)]
    content_block: Option<&'a RawValue>,
    #[serde(borrow)]
    delta: Option<&'a RawValue>,
    #[serde(borrow)]
    usage: Option<&'a RawValue>,
    #[serde(borrow)]
    error: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct MessageStart {
    usage: Option<WireUsage>,
}

#[derive(Deserialize)]
struct WireUsage {
    input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    output_tokens_details: Option<OutputTokensDetails>,
}

/// The part of `output_tokens` spent on reasoning.
#[derive(Deserialize)]
struct OutputTokensDetails {
    thinking_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct ContentBlock<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow)]
    id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    name: Option<Cow<'a, str>>,
    #[serde(borrow)]
    text: Option<Cow<'a, str>>,
    #[serde(borrow)]
    thinking: Option<Cow<'a, str>>,
    #[serde(borrow)]
    signature: Option<Cow<'a, str>>,
    #[serde(borrow)]
    input: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Delta<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow)]
    text: Option<Cow<'a, str>>,
    #[serde(borrow)]
    partial_json: Option<Cow<'a, str>>,
    #[serde(borrow)]
    thinking: Option<Cow<'a, str>>,
    #[serde(borrow)]
    signature: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct MessageDelta<'a> {
    #[serde(borrow)]
    stop_reason: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct WireError<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow)]
    message: Option<Cow<'a, str>>,
}

#[derive(serde::Serialize)]
struct ThinkingOut<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    thinking: &'a str,
    signature: &'a str,
}
