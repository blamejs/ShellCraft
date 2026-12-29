//! The request body and headers of a streamed Responses API call.
//!
//! The body follows https://developers.openai.com/api/reference/resources/responses/methods/create:
//!
//! - `model`, `store: false` and `stream: true`, which a ChatGPT plan sign-in requires
//!   (https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations). With
//!   `store: false` each reasoning item in the reply carries its `encrypted_content`
//!   (https://developers.openai.com/api/docs/guides/reasoning); `include:
//!   ["reasoning.encrypted_content"]` asks for it as well, which that page says the API still
//!   accepts.
//! - `max_output_tokens`, only when the wire format was made with
//!   [`OpenAiWire::with_output_limit`] and the request sets a limit.
//! - `input`, the whole conversation as input items:
//!   - The system blocks, as one `developer` message with an `input_text` part per block. A plan
//!     sign-in rejects `system` messages, and top-level `instructions` cannot hold a cache
//!     breakpoint (https://developers.openai.com/api/docs/guides/prompt-caching).
//!   - A user message's text, images and documents, as `message` items with `input_text`,
//!     `input_image` and `input_file` parts. Inline bytes are sent as a base64 `data:` URL, and an
//!     uploaded file by `file_id` (https://developers.openai.com/api/docs/guides/images-vision,
//!     https://developers.openai.com/api/docs/guides/file-inputs).
//!   - An assistant message's text, as one `message` item per text part with the text as its
//!     content. Text that a kept assistant message item follows is sent as that item instead
//!     (see below).
//!   - A tool call, as a `function_call` item with its arguments as a JSON string, and with the
//!     namespace when the tools are grouped in one.
//!   - A tool result, as a `function_call_output` item. The API has no field for a failed call,
//!     so the result's text is sent as it is.
//!   - A kept output item, byte for byte, as the decoder stored it, when it came from the same
//!     provider id: a reasoning item, or an assistant message item that carries a `phase`. The
//!     conversation-state and reasoning pages ask for both to be sent back as they arrived, so
//!     the model can tell an update before a tool call from a final answer
//!     (https://developers.openai.com/api/docs/guides/conversation-state,
//!     https://developers.openai.com/api/docs/guides/reasoning). A kept message item is sent in
//!     place of its own text, the end of the run of text parts right before it in the same
//!     message; text earlier in that run stays a text item. When the run does not end with the
//!     item's text, the text was changed after the reply, so the text is sent and the item is
//!     left out. Items from another provider are left out, since this API cannot read them.
//!
//!   Parts keep their order, so a message whose text, tool calls and results alternate becomes
//!   several items in the same order. Empty text parts and empty system blocks are left out.
//! - `tools`, each a `function` with its JSON schema as `parameters`, grouped in one `namespace`
//!   unless the wire format was made with [`OpenAiWire::without_tool_namespace`]. The encoder
//!   sends `strict: false` by default to preserve optional parameters. Use
//!   [`OpenAiWire::with_strict_tools`] to send `strict: true` for every function when all schemas
//!   meet the API's strict schema requirements
//!   (https://developers.openai.com/api/docs/guides/function-calling). A tool or namespace name
//!   must be 1 to 128 ASCII letters, digits, `_` or `-`.
//! - `reasoning.effort`, when the request sets an effort. A request with [`Thinking::Off`] sends
//!   `none` in its place, the value that turns reasoning off
//!   (https://developers.openai.com/api/docs/guides/reasoning), to the models of
//!   [`OpenAiWire::thinking_off_models`] ([`crate::THINKING_OFF_MODELS`] by default). For any other
//!   model it fails with [`CallError::Invalid`] before anything is written.
//! - `prompt_cache_key`, the request's session key, when it is not empty.
//!
//! A cache breakpoint becomes `prompt_cache_breakpoint: {"mode": "explicit"}` on the last part
//! that can carry one: an `input_text` part of the developer message, or the last text, image,
//! file or tool result of a message. A breakpoint on an empty system block goes on the block
//! before it. An assistant message's text cannot carry one, so a breakpoint on an assistant
//! message without a tool result is not sent. A tool result that carries one is sent as a list
//! with one `input_text` part.
//!
//! Tool arguments, tool schemas and kept output items are JSON text. Each is checked to be one JSON
//! object before it is written, so a damaged value fails the call here with
//! [`CallError::Invalid`] instead of sending a body the API cannot parse. So do an image or file
//! in an assistant message, a media type that is not a plain `type/subtype` name, and a tool
//! result longer than the 10,485,760 characters the API accepts.

use std::borrow::Cow;
use std::io::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use craft_chat::{
    CacheHint, CallError, Effort, FileKind, FileRef, FileSource, Head, Message, Opaque, Part, Request, Role, SystemBlock, Thinking, ToolDef,
};
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::{OpenAiWire, RESPONSES_PATH};

const BREAKPOINT: &[u8] = br#","prompt_cache_breakpoint":{"mode":"explicit"}"#;

/// The longest tool result the API accepts, in characters.
pub const MAX_TOOL_OUTPUT: usize = 10_485_760;

/// The longest tool or namespace name, in bytes.
pub const MAX_NAME: usize = 128;

pub(crate) fn encode(wire: &OpenAiWire, request: &Request, body: &mut Vec<u8>) -> Result<Head, CallError> {
    // Checked first, so that a model whose reasoning cannot be turned off fails before the
    // conversation is written.
    let reasoning: &[u8] = match (request.options.thinking, request.options.effort) {
        (Thinking::Off, _) if wire.thinking_off.contains(&request.model) => br#","reasoning":{"effort":"none"}"#,
        (Thinking::Off, _) => return Err(invalid(&format!("reasoning cannot be turned off for the model {:?}", request.model))),
        (Thinking::Default, None) => b"",
        (Thinking::Default, Some(Effort::Low)) => br#","reasoning":{"effort":"low"}"#,
        (Thinking::Default, Some(Effort::Medium)) => br#","reasoning":{"effort":"medium"}"#,
        (Thinking::Default, Some(Effort::High)) => br#","reasoning":{"effort":"high"}"#,
    };

    body.extend_from_slice(br#"{"model":"#);
    string(body, &request.model)?;
    body.extend_from_slice(br#","store":false,"stream":true,"include":["reasoning.encrypted_content"]"#);
    if let (true, Some(max_output)) = (wire.output_limit, request.options.max_output) {
        write!(body, r#","max_output_tokens":{max_output}"#).map_err(|_| invalid("the request body could not be written"))?;
    }

    body.extend_from_slice(br#","input":["#);
    let mut input = Input { body, any: false };
    system(wire, &request.system, &mut input)?;
    for message in &request.messages {
        self::message(wire, message, &mut input)?;
    }
    body.push(b']');

    if !request.tools.is_empty() {
        body.extend_from_slice(br#","tools":["#);
        if let Some((name, description)) = &wire.namespace {
            check_name(name, "namespace")?;
            body.extend_from_slice(br#"{"type":"namespace","name":"#);
            string(body, name)?;
            body.extend_from_slice(br#","description":"#);
            string(body, description)?;
            body.extend_from_slice(br#","tools":["#);
            tools(&request.tools, wire.strict_tools(), body)?;
            body.extend_from_slice(b"]}");
        } else {
            tools(&request.tools, wire.strict_tools(), body)?;
        }
        body.push(b']');
    }

    body.extend_from_slice(reasoning);
    if !request.session.as_str().is_empty() {
        body.extend_from_slice(br#","prompt_cache_key":"#);
        string(body, request.session.as_str())?;
    }
    body.push(b'}');

    Ok(Head {
        path: RESPONSES_PATH.into(),
        headers: vec![("content-type".into(), "application/json".into()), ("accept".into(), "text/event-stream".into())],
    })
}

/// The items of `input`, with the commas between them.
struct Input<'a> {
    body: &'a mut Vec<u8>,
    any: bool,
}

impl Input<'_> {
    /// Starts an item.
    fn item(&mut self) {
        if self.any {
            self.body.push(b',');
        }
        self.any = true;
    }

    /// Starts a part of the open user message, opening one first when none is open.
    fn content(&mut self, open: &mut bool) {
        if *open {
            self.body.push(b',');
        } else {
            self.item();
            self.body.extend_from_slice(br#"{"type":"message","role":"user","content":["#);
            *open = true;
        }
    }

    /// Ends the open user message, if one is open.
    fn end(&mut self, open: &mut bool) {
        if std::mem::take(open) {
            self.body.extend_from_slice(b"]}");
        }
    }
}

/// Writes the non-empty system blocks as one developer message. A breakpoint on an empty block
/// goes on the block written before it, which ends the same prefix. Each part is closed when the
/// next one starts, so a later breakpoint can still be added to it.
fn system(wire: &OpenAiWire, blocks: &[SystemBlock], input: &mut Input<'_>) -> Result<(), CallError> {
    let mut written = false;
    let mut cache = false;
    for block in blocks {
        let breakpoint = wire.cache_breakpoints && block.cache == CacheHint::Breakpoint;
        if block.text.is_empty() {
            cache |= breakpoint && written;
            continue;
        }
        if written {
            close(input.body, cache);
            input.body.push(b',');
        } else {
            input.item();
            input.body.extend_from_slice(br#"{"type":"message","role":"developer","content":["#);
        }
        input.body.extend_from_slice(br#"{"type":"input_text","text":"#);
        string(input.body, &block.text)?;
        written = true;
        cache = breakpoint;
    }
    if written {
        close(input.body, cache);
        input.body.extend_from_slice(b"]}");
    }
    Ok(())
}

fn message(wire: &OpenAiWire, message: &Message, input: &mut Input<'_>) -> Result<(), CallError> {
    // The breakpoint goes on the last part written that can carry one.
    let cached = match message.cache {
        CacheHint::Breakpoint if wire.cache_breakpoints => {
            message.parts.iter().rposition(|part| sent(wire, part) && carries_breakpoint(message.role, part))
        }
        _ => None,
    };
    let plan = plan(wire, message);
    let mut open = false;
    for (i, part) in message.parts.iter().enumerate() {
        match plan.get(i) {
            Some(Plan::Skip) => continue,
            Some(Plan::After(prefix)) if !prefix.is_empty() => {
                input.item();
                input.body.extend_from_slice(br#"{"type":"message","role":"assistant","content":"#);
                string(input.body, prefix)?;
                input.body.push(b'}');
            }
            _ => {}
        }
        if !sent(wire, part) {
            continue;
        }
        let cache = cached == Some(i);
        match (message.role, part) {
            (Role::User, Part::Text(text)) => {
                input.content(&mut open);
                input.body.extend_from_slice(br#"{"type":"input_text","text":"#);
                string(input.body, text)?;
                close(input.body, cache);
            }
            (Role::User, Part::File(file)) => {
                input.content(&mut open);
                self::file(file, input.body)?;
                close(input.body, cache);
            }
            (Role::Assistant, Part::Text(text)) => {
                input.item();
                input.body.extend_from_slice(br#"{"type":"message","role":"assistant","content":"#);
                string(input.body, text)?;
                input.body.push(b'}');
            }
            (Role::Assistant, Part::File(_)) => return Err(invalid("an image or file can be sent only in a user message")),
            (_, Part::ToolCall { id, name, arguments }) => {
                input.end(&mut open);
                input.item();
                call(wire, id, name, arguments, input.body)?;
            }
            (_, Part::ToolResult { call_id, content, .. }) => {
                input.end(&mut open);
                input.item();
                output(call_id, content, cache, input.body)?;
            }
            (_, Part::Opaque(opaque)) => {
                input.end(&mut open);
                input.item();
                input.body.extend_from_slice(kept(opaque)?.0.as_bytes());
            }
        }
    }
    input.end(&mut open);
    Ok(())
}

/// Whether `part` is written: every part except empty text and reasoning from another provider.
fn sent(wire: &OpenAiWire, part: &Part) -> bool {
    match part {
        Part::Text(text) => !text.is_empty(),
        Part::Opaque(opaque) => opaque.provider() == wire.provider,
        Part::File(_) | Part::ToolCall { .. } | Part::ToolResult { .. } => true,
    }
}

/// Whether `part` of a message from `role` is written in a form that takes a breakpoint.
fn carries_breakpoint(role: Role, part: &Part) -> bool {
    match part {
        Part::Text(_) | Part::File(_) => role == Role::User,
        Part::ToolResult { .. } => true,
        Part::ToolCall { .. } | Part::Opaque(_) => false,
    }
}

/// Ends a part, with a breakpoint when `cache` is set.
fn close(body: &mut Vec<u8>, cache: bool) {
    if cache {
        body.extend_from_slice(BREAKPOINT);
    }
    body.push(b'}');
}

fn call(wire: &OpenAiWire, id: &str, name: &str, arguments: &str, body: &mut Vec<u8>) -> Result<(), CallError> {
    let arguments = if trim_json(arguments).is_empty() {
        "{}"
    } else {
        object(arguments).ok_or_else(|| invalid("a tool call's arguments are not a JSON object"))?
    };
    body.extend_from_slice(br#"{"type":"function_call","call_id":"#);
    string(body, id)?;
    body.extend_from_slice(br#","name":"#);
    string(body, name)?;
    if let Some((namespace, _)) = &wire.namespace {
        body.extend_from_slice(br#","namespace":"#);
        string(body, namespace)?;
    }
    body.extend_from_slice(br#","arguments":"#);
    string(body, arguments)?;
    body.push(b'}');
    Ok(())
}

fn output(call_id: &str, content: &str, cache: bool, body: &mut Vec<u8>) -> Result<(), CallError> {
    // Each character takes at least one byte, so only a longer text needs counting.
    if content.len() > MAX_TOOL_OUTPUT && content.chars().count() > MAX_TOOL_OUTPUT {
        return Err(invalid("a tool result is longer than the API accepts"));
    }
    body.extend_from_slice(br#"{"type":"function_call_output","call_id":"#);
    string(body, call_id)?;
    body.extend_from_slice(br#","output":"#);
    if cache {
        body.extend_from_slice(br#"[{"type":"input_text","text":"#);
        string(body, content)?;
        close(body, true);
        body.push(b']');
    } else {
        string(body, content)?;
    }
    body.push(b'}');
    Ok(())
}

/// Writes an image or file part up to, not including, its closing brace.
fn file(file: &FileRef, body: &mut Vec<u8>) -> Result<(), CallError> {
    match (file.kind, &file.source) {
        (FileKind::Image, FileSource::Uploaded(id)) => {
            body.extend_from_slice(br#"{"type":"input_image","file_id":"#);
            string(body, id)?;
        }
        (FileKind::Document, FileSource::Uploaded(id)) => {
            body.extend_from_slice(br#"{"type":"input_file","file_id":"#);
            string(body, id)?;
        }
        (FileKind::Image, FileSource::Inline(bytes)) => {
            body.extend_from_slice(br#"{"type":"input_image","image_url":"#);
            data_url(&file.media_type, bytes, body)?;
        }
        (FileKind::Document, FileSource::Inline(bytes)) => {
            // The API asks for a file name beside inline data. The name is this crate's own; its
            // extension comes from the media type.
            body.extend_from_slice(br#"{"type":"input_file","filename":"document"#);
            if let Some(extension) = extension(&file.media_type) {
                body.push(b'.');
                body.extend_from_slice(extension.as_bytes());
            }
            body.push(b'"');
            body.extend_from_slice(br#","file_data":"#);
            data_url(&file.media_type, bytes, body)?;
        }
    }
    Ok(())
}

/// The media types of documents that get a file name extension, from the file-input page's table
/// of supported types (https://developers.openai.com/api/docs/guides/file-inputs).
pub const EXTENSIONS: [(&str, &str); 17] = [
    ("application/pdf", "pdf"),
    ("application/vnd.openxmlformats-officedocument.wordprocessingml.document", "docx"),
    ("application/msword", "doc"),
    ("application/rtf", "rtf"),
    ("text/rtf", "rtf"),
    ("application/vnd.oasis.opendocument.text", "odt"),
    ("application/vnd.openxmlformats-officedocument.presentationml.presentation", "pptx"),
    ("application/vnd.ms-powerpoint", "ppt"),
    ("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", "xlsx"),
    ("application/vnd.ms-excel", "xls"),
    ("text/csv", "csv"),
    ("application/csv", "csv"),
    ("text/plain", "txt"),
    ("text/markdown", "md"),
    ("text/html", "html"),
    ("application/json", "json"),
    ("text/xml", "xml"),
];

/// The file name extension of a document of `media_type`, from [`EXTENSIONS`], in any case.
fn extension(media_type: &str) -> Option<&'static str> {
    EXTENSIONS.iter().find(|(name, _)| name.eq_ignore_ascii_case(media_type)).map(|&(_, extension)| extension)
}

/// Writes `bytes` as the JSON string of a base64 `data:` URL of `media_type`.
fn data_url(media_type: &str, bytes: &[u8], body: &mut Vec<u8>) -> Result<(), CallError> {
    if !media_type_ok(media_type) {
        return Err(invalid("a file's media type is not a type/subtype name"));
    }
    body.extend_from_slice(b"\"data:");
    body.extend_from_slice(media_type.as_bytes());
    body.extend_from_slice(b";base64,");
    let len = base64::encoded_len(bytes.len(), true).ok_or_else(|| invalid("an inline file is too large to encode"))?;
    let start = body.len();
    body.resize(start + len, 0);
    let written =
        STANDARD.encode_slice(bytes, body.get_mut(start..).unwrap_or_default()).map_err(|_| invalid("an inline file could not be encoded"))?;
    body.truncate(start + written);
    body.push(b'"');
    Ok(())
}

/// Whether `media_type` is a `type/subtype` name of at most 127 characters each, made of the
/// characters RFC 6838 allows in a name, so it can be written into a URL and a JSON string as is.
fn media_type_ok(media_type: &str) -> bool {
    let name = |part: &str| (1..=127).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(&b));
    media_type.split_once('/').is_some_and(|(kind, subtype)| name(kind) && name(subtype))
}

fn tools(tools: &[ToolDef], strict: bool, body: &mut Vec<u8>) -> Result<(), CallError> {
    let strict_field: &[u8] = if strict { br#","strict":true}"# } else { br#","strict":false}"# };
    for (i, tool) in tools.iter().enumerate() {
        if i > 0 {
            body.push(b',');
        }
        check_name(&tool.name, "tool")?;
        let schema = object(&tool.schema).ok_or_else(|| invalid(&format!("the schema of the tool {:?} is not a JSON object", tool.name)))?;
        body.extend_from_slice(br#"{"type":"function","name":"#);
        string(body, &tool.name)?;
        body.extend_from_slice(br#","description":"#);
        string(body, &tool.description)?;
        body.extend_from_slice(br#","parameters":"#);
        body.extend_from_slice(schema.as_bytes());
        body.extend_from_slice(strict_field);
    }
    Ok(())
}

/// Checks that `name` is 1 to [`MAX_NAME`] ASCII letters, digits, `_` or `-`, the form the API
/// accepts for a function name.
fn check_name(name: &str, what: &str) -> Result<(), CallError> {
    if (1..=MAX_NAME).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        Ok(())
    } else {
        Err(invalid(&format!("the {what} name {name:?} is not 1 to {MAX_NAME} letters, digits, '_' or '-'")))
    }
}

#[derive(Deserialize)]
struct Kind<'a> {
    #[serde(rename = "type", borrow)]
    kind: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    role: Option<std::borrow::Cow<'a, str>>,
}

/// The kinds of output item that are kept and sent back as they arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kept {
    Reasoning,
    AssistantMessage,
}

/// The kept item's JSON text and its kind, checked to be one object of type `reasoning`, or of
/// type `message` with the role `assistant`.
fn kept(opaque: &Opaque) -> Result<(&str, Kept), CallError> {
    let fault = || invalid("a kept output item is not one this API sent");
    let text = std::str::from_utf8(opaque.data()).map_err(|_| fault())?;
    let text = trim_json(text);
    // Serde also accepts a sequence for a struct. Retained items must be objects.
    if !text.starts_with('{') {
        return Err(fault());
    }
    let item: Kind<'_> = serde_json::from_str(text).map_err(|_| fault())?;
    match (item.kind.as_ref(), item.role.as_deref()) {
        ("reasoning", _) => Ok((text, Kept::Reasoning)),
        ("message", Some("assistant")) => Ok((text, Kept::AssistantMessage)),
        _ => Err(fault()),
    }
}

/// What is written for a part of an assistant message.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Plan {
    /// The part as usual.
    Send,
    /// Nothing: a text part that the kept message item after it holds, or a kept message item
    /// whose text the parts before it do not end with.
    Skip,
    /// A kept message item, after the text that came before its own, sent as a text item.
    After(String),
}

/// What is written for each part of `message`. A kept message item of this provider holds the
/// text that streamed right before it, so when the run of text parts before it ends with the
/// item's text, the item is sent in place of that text and any text before it stays a text item.
/// When the run ends with other text, the caller changed it, so the text is sent and the item
/// is not. An item with no text parts before it is sent alone. An empty plan sends every part
/// as usual.
fn plan(wire: &OpenAiWire, message: &Message) -> Vec<Plan> {
    let mut plan = Vec::new();
    if message.role != Role::Assistant {
        return plan;
    }
    let mut run = 0;
    for (i, part) in message.parts.iter().enumerate() {
        if let Part::Text(_) = part {
            run += 1;
            continue;
        }
        if run > 0
            && let Part::Opaque(opaque) = part
            && opaque.provider() == wire.provider
            && let Ok((item, Kept::AssistantMessage)) = kept(opaque)
        {
            if plan.is_empty() {
                plan = vec![Plan::Send; message.parts.len()];
            }
            let before = message.parts.get(i - run..i).unwrap_or_default();
            let joined = match before {
                [Part::Text(text)] => Cow::Borrowed(text.as_str()),
                _ => Cow::Owned(before.iter().filter_map(|part| if let Part::Text(text) = part { Some(text.as_str()) } else { None }).collect()),
            };
            let said = said(item);
            match said.as_deref().and_then(|said| joined.strip_suffix(said)) {
                Some(prefix) => {
                    plan.iter_mut().take(i).skip(i - run).for_each(|step| *step = Plan::Skip);
                    if let Some(step) = plan.get_mut(i) {
                        *step = Plan::After(prefix.to_owned());
                    }
                }
                None => {
                    if let Some(step) = plan.get_mut(i) {
                        *step = Plan::Skip;
                    }
                }
            }
        }
        run = 0;
    }
    plan
}

#[derive(Deserialize)]
struct Said<'a> {
    #[serde(borrow)]
    content: Vec<SaidPart<'a>>,
}

#[derive(Deserialize)]
struct SaidPart<'a> {
    #[serde(borrow)]
    text: Option<std::borrow::Cow<'a, str>>,
    #[serde(borrow)]
    refusal: Option<std::borrow::Cow<'a, str>>,
}

/// The text of a message item: its `output_text` and `refusal` parts, in order, as the decoder
/// passed them on.
fn said(item: &str) -> Option<Cow<'_, str>> {
    let mut said: Said<'_> = serde_json::from_str(item).ok()?;
    let text = match said.content.as_mut_slice() {
        [part] => part.text.take().or_else(|| part.refusal.take()).unwrap_or_default(),
        parts => Cow::Owned(parts.iter().filter_map(|part| part.text.as_deref().or(part.refusal.as_deref())).collect()),
    };
    Some(text)
}

/// `text` without surrounding whitespace, when it is exactly one JSON object.
fn object(text: &str) -> Option<&str> {
    let raw: &RawValue = serde_json::from_str(text).ok()?;
    let raw = raw.get().trim();
    raw.starts_with('{').then_some(raw)
}

/// `text` without the white space JSON allows around it: space, tab, line feed and carriage
/// return. `str::trim` also removes characters JSON does not allow there, such as U+00A0.
pub(crate) fn trim_json(text: &str) -> &str {
    text.trim_matches([' ', '\t', '\n', '\r'])
}

/// Writes `text` as a JSON string.
fn string(body: &mut Vec<u8>, text: &str) -> Result<(), CallError> {
    serde_json::to_writer(&mut *body, text).map_err(|_| invalid("the request body could not be written"))
}

fn invalid(message: &str) -> CallError {
    CallError::Invalid { status: None, message: message.to_owned() }
}
