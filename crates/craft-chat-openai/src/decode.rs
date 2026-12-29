//! [`OpenAiDecoder`]: the streamed events of a Responses API reply.
//!
//! The events follow https://developers.openai.com/api/reference/resources/responses/streaming-events.
//! Each event's `data` is a JSON object whose `type` names the event; the SSE event name is not
//! read. Output items are told apart by their `output_index`.
//!
//! | Event | What the decoder yields |
//! |-------|-------------------------|
//! | `response.output_item.added` | [`Event::ToolCallStart`] for a `function_call` item, with its `call_id` and `name`; other items are opened |
//! | `response.output_text.delta` | [`Event::Text`] |
//! | `response.refusal.delta` | [`Event::Text`]; the reply then stops with [`StopReason::Refused`] |
//! | `response.function_call_arguments.delta` | [`Event::ToolArguments`] |
//! | `response.output_item.done` | [`Event::ToolCallEnd`] for a function call, after its `arguments` when no delta carried them; [`Event::Opaque`] for a `reasoning` item and for an assistant `message` item that carries a `phase` |
//! | `response.completed` | [`Event::Usage`], then [`Event::Stop`]: [`StopReason::ToolUse`] when the reply holds a function call, else [`StopReason::EndTurn`] |
//! | `response.incomplete` | [`Event::Usage`], then [`Event::Stop`] from `incomplete_details.reason` |
//! | `response.failed`, `error` | the call's error |
//!
//! A `reasoning` item is kept as the item the `response.output_item.done` event carries, byte for
//! byte, since the reasoning page says the `encrypted_content` of the `added` event may be
//! incomplete (https://developers.openai.com/api/docs/guides/reasoning). An assistant `message`
//! item that carries a `phase` (`commentary` for an update before a tool call, `final_answer` for
//! the answer) is kept the same way after its text, since the reasoning page asks for each phase
//! to be sent back. Each kept item is tagged with the provider id and an empty account, which the
//! caller fills in, and goes back unchanged in the next request, in place of the text that
//! streamed before it.
//!
//! Usage comes from the final response's `usage`. `input_tokens` counts every input token, so the
//! uncached count is what remains after `input_tokens_details.cached_tokens` and
//! `cache_write_tokens` (https://developers.openai.com/api/docs/guides/prompt-caching); reasoning
//! tokens are `output_tokens_details.reasoning_tokens`, which `output_tokens` also counts.
//!
//! Events and item types the decoder does not know are skipped, as are the `done` events that
//! repeat text the deltas already carried. A delta or `done` for an `output_index` that is not
//! open, a second `added` for an open index, a delta that does not fit its item, a `done` whose
//! item type differs from the `added` one, and `response.completed` while an item is still open
//! are faults.
//!
//! # Limits
//!
//! At most [`MAX_OPEN_ITEMS`] output items are open at once, and a kept item holds at most
//! [`MAX_KEPT`] bytes. Past either limit the reply fails with [`Fault::Malformed`].

use std::borrow::Cow;
use std::fmt;

use craft_chat::{CallError, Event, Fault, Opaque, SseEvent, StopReason, StreamDecoder, TokenUsage};
use serde::de::Visitor;
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;

use crate::encode::trim_json;
use crate::refusal;

/// The most output items open at one time.
pub const MAX_OPEN_ITEMS: usize = 64;

/// The largest reasoning or message item kept, in bytes of its JSON text.
pub const MAX_KEPT: usize = 16 << 20;

/// Decodes the events of one streamed Responses API reply.
#[derive(Debug)]
pub struct OpenAiDecoder {
    provider: String,
    open: Vec<(u32, Item)>,
    called: bool,
    refused: bool,
}

#[derive(Debug)]
enum Item {
    Message,
    Call { streamed: bool },
    Reasoning,
    Skipped(Box<str>),
}

impl OpenAiDecoder {
    /// A decoder whose kept items are tagged with `provider`.
    pub fn new(provider: impl Into<String>) -> Self {
        Self { provider: provider.into(), open: Vec::new(), called: false, refused: false }
    }

    fn item(&mut self, index: u32) -> Result<&mut Item, CallError> {
        self.open.iter_mut().find(|(i, _)| *i == index).map(|(_, item)| item).ok_or(MALFORMED)
    }

    fn added(&mut self, index: u32, item: &RawValue, out: &mut Vec<Event>) -> Result<(), CallError> {
        if self.open.iter().any(|(i, _)| *i == index) || self.open.len() >= MAX_OPEN_ITEMS {
            return Err(MALFORMED);
        }
        let wire: AddedItem<'_> = serde_json::from_str(object(item)?).map_err(|_| MALFORMED)?;
        let kind = wire.kind.as_ref();
        let (id, name) = if KNOWN_ITEMS.contains(&kind) {
            item_string(wire.arguments)?;
            item_string(wire.role)?;
            item_string(wire.phase)?;
            (item_string(wire.call_id)?, item_string(wire.name)?)
        } else {
            (None, None)
        };
        let item = match kind {
            "message" => Item::Message,
            "function_call" => {
                let (Some(id), Some(name)) = (id, name) else { return Err(MALFORMED) };
                out.push(Event::ToolCallStart { index, id: id.into_owned(), name: name.into_owned() });
                self.called = true;
                Item::Call { streamed: false }
            }
            "reasoning" => Item::Reasoning,
            _ => Item::Skipped(wire.kind.into_owned().into_boxed_str()),
        };
        self.open.push((index, item));
        Ok(())
    }

    fn done(&mut self, index: u32, raw: &RawValue, out: &mut Vec<Event>) -> Result<(), CallError> {
        let at = self.open.iter().position(|(i, _)| *i == index).ok_or(MALFORMED)?;
        let (_, item) = self.open.swap_remove(at);
        let text = object(raw)?;
        if let Item::Skipped(expected) = &item {
            let skipped: AddedItem<'_> = serde_json::from_str(text).map_err(|_| MALFORMED)?;
            return if skipped.kind.as_ref() == expected.as_ref() { Ok(()) } else { Err(MALFORMED) };
        }
        let (kind, role, phase, arguments) = if matches!(item, Item::Call { streamed: false }) {
            let wire: WireItem<'_, ItemString<'_>> = serde_json::from_str(text).map_err(|_| MALFORMED)?;
            (wire.kind, wire.role, wire.phase, wire.arguments.map(|value| value.0))
        } else {
            let wire: WireItem<'_, CheckedArguments> = serde_json::from_str(text).map_err(|_| MALFORMED)?;
            (wire.kind, wire.role, wire.phase, None)
        };
        match (item, kind.as_ref()) {
            // A message with a phase is kept, so the next request can send the phase back.
            (Item::Message, "message") if phase.is_some() && role.as_deref() == Some("assistant") => self.keep(raw, out)?,
            (Item::Message, "message") => {}
            (Item::Reasoning, "reasoning") => self.keep(raw, out)?,
            (Item::Call { streamed }, "function_call") => {
                // An item that arrives with its arguments and no nonempty deltas keeps those arguments.
                if let (false, Some(arguments)) = (streamed, arguments) {
                    let trimmed = trim_json(&arguments);
                    if !trimmed.is_empty() {
                        let delta = if trimmed.len() == arguments.len() { arguments.into_owned() } else { trimmed.to_owned() };
                        out.push(Event::ToolArguments { index, delta });
                    }
                }
                out.push(Event::ToolCallEnd { index });
            }
            _ => return Err(MALFORMED),
        }
        Ok(())
    }

    /// Yields the item of a `done` event as an [`Event::Opaque`], byte for byte.
    fn keep(&self, raw: &RawValue, out: &mut Vec<Event>) -> Result<(), CallError> {
        let text = raw.get().trim();
        if text.len() > MAX_KEPT {
            return Err(MALFORMED);
        }
        out.push(Event::Opaque(Opaque::new(self.provider.clone(), "", text.as_bytes().to_vec())));
        Ok(())
    }

    /// Reads the final response of `response.completed` or `response.incomplete`, yields its usage,
    /// and returns why it is incomplete, when it says.
    fn finish<'a>(&mut self, response: Option<&'a RawValue>, out: &mut Vec<Event>) -> Result<Option<WireIncomplete<'a>>, CallError> {
        let response: WireResponse<'_> = serde_json::from_str(response.ok_or(MALFORMED)?.get()).map_err(|_| MALFORMED)?;
        if let Some(usage) = response.usage {
            out.push(Event::Usage(usage.tokens()));
        }
        Ok(response.incomplete_details)
    }
}

const MALFORMED: CallError = CallError::Transport(Fault::Malformed);

/// The output item types this decoder reads. Items of any other type are skipped.
const KNOWN_ITEMS: [&str; 3] = ["message", "function_call", "reasoning"];

/// The JSON text of an output item, which must be an object. The structs the item is read into
/// would also read a JSON array.
fn object(item: &RawValue) -> Result<&str, CallError> {
    let text = item.get();
    if text.trim_start().starts_with('{') { Ok(text) } else { Err(MALFORMED) }
}

impl StreamDecoder for OpenAiDecoder {
    fn decode(&mut self, event: &SseEvent, out: &mut Vec<Event>) -> Result<(), CallError> {
        let frame: Frame<'_> = serde_json::from_str(&event.data).map_err(|_| MALFORMED)?;
        match frame.kind.as_ref() {
            "response.output_item.added" => self.added(frame.output_index.ok_or(MALFORMED)?, frame.item.ok_or(MALFORMED)?, out)?,
            "response.output_item.done" => self.done(frame.output_index.ok_or(MALFORMED)?, frame.item.ok_or(MALFORMED)?, out)?,
            kind @ ("response.output_text.delta" | "response.refusal.delta") => {
                let index = frame.output_index.ok_or(MALFORMED)?;
                let delta = frame.delta.ok_or(MALFORMED)?;
                match self.item(index)? {
                    Item::Message => {}
                    Item::Skipped(_) => return Ok(()),
                    Item::Call { .. } | Item::Reasoning => return Err(MALFORMED),
                }
                if kind == "response.refusal.delta" {
                    self.refused = true;
                }
                if !delta.is_empty() {
                    out.push(Event::Text(delta.into_owned()));
                }
            }
            "response.function_call_arguments.delta" => {
                let index = frame.output_index.ok_or(MALFORMED)?;
                let delta = frame.delta.ok_or(MALFORMED)?;
                match self.item(index)? {
                    Item::Call { streamed } => {
                        if !delta.is_empty() {
                            *streamed = true;
                        }
                    }
                    Item::Skipped(_) => return Ok(()),
                    Item::Message | Item::Reasoning => return Err(MALFORMED),
                }
                if !delta.is_empty() {
                    out.push(Event::ToolArguments { index, delta: delta.into_owned() });
                }
            }
            "response.completed" => {
                if !self.open.is_empty() {
                    return Err(MALFORMED);
                }
                self.finish(frame.response, out)?;
                out.push(Event::Stop(if self.refused {
                    StopReason::Refused
                } else if self.called {
                    StopReason::ToolUse
                } else {
                    StopReason::EndTurn
                }));
            }
            "response.incomplete" => {
                let details = self.finish(frame.response, out)?;
                self.open.clear();
                let reason = details.and_then(|d| d.reason);
                out.push(Event::Stop(match reason.as_deref() {
                    Some("max_output_tokens") => StopReason::MaxOutput,
                    Some("content_filter") => StopReason::Refused,
                    Some(other) => StopReason::Other(other.to_owned()),
                    None => StopReason::Other("incomplete".to_owned()),
                }));
            }
            "response.failed" => {
                let response: WireFailed<'_> = serde_json::from_str(frame.response.ok_or(MALFORMED)?.get()).map_err(|_| MALFORMED)?;
                let error = response.error.unwrap_or_default();
                return Err(refusal::stream_error(error.code.as_deref(), error.message.as_deref().unwrap_or_default(), false));
            }
            "error" => {
                return Err(refusal::stream_error(frame.code.as_deref(), frame.message.as_deref().unwrap_or_default(), frame.param.is_some()));
            }
            // `response.created`, `response.in_progress`, the `done` events that repeat text, the
            // reasoning summary events, the events of hosted tools, and event types added after
            // this decoder was written.
            _ => {}
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Frame<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    output_index: Option<u32>,
    #[serde(borrow)]
    item: Option<&'a RawValue>,
    #[serde(borrow)]
    delta: Option<Cow<'a, str>>,
    #[serde(borrow)]
    response: Option<&'a RawValue>,
    #[serde(borrow)]
    code: Option<Cow<'a, str>>,
    #[serde(borrow)]
    message: Option<Cow<'a, str>>,
    #[serde(borrow)]
    param: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct AddedItem<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow)]
    call_id: Option<&'a RawValue>,
    #[serde(borrow)]
    name: Option<&'a RawValue>,
    #[serde(borrow)]
    arguments: Option<&'a RawValue>,
    #[serde(borrow)]
    role: Option<&'a RawValue>,
    #[serde(borrow)]
    phase: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct ItemString<'a>(#[serde(borrow)] Cow<'a, str>);

fn item_string(field: Option<&RawValue>) -> Result<Option<Cow<'_, str>>, CallError> {
    field.map(|raw| serde_json::from_str::<ItemString<'_>>(raw.get()).map(|value| value.0).map_err(|_| MALFORMED)).transpose()
}

/// Checks the string in a completed item without keeping an echoed copy of arguments already sent.
struct CheckedArguments;

impl<'de> Deserialize<'de> for CheckedArguments {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_str(Self)
    }
}

impl Visitor<'_> for CheckedArguments {
    type Value = Self;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string")
    }

    fn visit_str<E>(self, _: &str) -> Result<Self, E> {
        Ok(self)
    }
}

#[derive(Deserialize)]
struct WireItem<'a, Arguments> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    // Read only to check that a known item's `call_id` and `name` are strings.
    #[serde(rename = "call_id", borrow)]
    _call_id: Option<Cow<'a, str>>,
    #[serde(rename = "name", borrow)]
    _name: Option<Cow<'a, str>>,
    arguments: Option<Arguments>,
    #[serde(borrow)]
    role: Option<Cow<'a, str>>,
    #[serde(borrow)]
    phase: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct WireResponse<'a> {
    usage: Option<WireUsage>,
    #[serde(borrow)]
    incomplete_details: Option<WireIncomplete<'a>>,
}

#[derive(Deserialize)]
struct WireIncomplete<'a> {
    #[serde(borrow)]
    reason: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct WireFailed<'a> {
    #[serde(borrow)]
    error: Option<WireFailure<'a>>,
}

#[derive(Default, Deserialize)]
struct WireFailure<'a> {
    #[serde(borrow)]
    code: Option<Cow<'a, str>>,
    #[serde(borrow)]
    message: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct WireUsage {
    input_tokens: Option<u64>,
    input_tokens_details: Option<InputDetails>,
    output_tokens: Option<u64>,
    output_tokens_details: Option<OutputDetails>,
}

#[derive(Deserialize)]
struct InputDetails {
    cached_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct OutputDetails {
    reasoning_tokens: Option<u64>,
}

impl WireUsage {
    fn tokens(&self) -> TokenUsage {
        let cache_read = self.input_tokens_details.as_ref().and_then(|d| d.cached_tokens).unwrap_or(0);
        let cache_write = self.input_tokens_details.as_ref().and_then(|d| d.cache_write_tokens).unwrap_or(0);
        TokenUsage {
            input: self.input_tokens.unwrap_or(0).saturating_sub(cache_read).saturating_sub(cache_write),
            cache_read,
            cache_write,
            output: self.output_tokens.unwrap_or(0),
            reasoning: self.output_tokens_details.as_ref().and_then(|d| d.reasoning_tokens).unwrap_or(0),
        }
    }
}
