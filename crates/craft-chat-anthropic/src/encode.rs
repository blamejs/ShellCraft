//! The request body and headers of a streamed Messages API call.
//!
//! The body follows https://platform.claude.com/docs/en/api/messages:
//!
//! - `model`, `max_tokens` (the request's output limit, else the wire format's default) and
//!   `stream: true`.
//! - `system` as text blocks, when the request has any.
//! - `messages`, each with its `role` and its parts as content blocks: `text`; `image` and
//!   `document` with a `base64` source for inline bytes or a `file` source for an uploaded file
//!   (https://platform.claude.com/docs/en/build-with-claude/files), except an inline `text/plain`
//!   document, which gets a `text` source holding its text (the API takes a `base64` document
//!   only as PDF); `tool_use` with the arguments as its `input` object; `tool_result`; and
//!   reasoning blocks. An inline `text/plain` document fails with [`CallError::Invalid`] when its
//!   media type has a malformed parameter or an empty parameter value, when its bytes are not
//!   UTF-8, when it declares a charset other than UTF-8 or US-ASCII, or when it declares US-ASCII
//!   and holds other bytes. Media type parameters use the syntax in
//!   [RFC 9110, Section 5.6.6](https://www.rfc-editor.org/rfc/rfc9110.html#section-5.6.6).
//! - `tools`, each with its JSON schema as `input_schema`, when the request has any.
//! - `thinking: {"type": "adaptive"}`, when the model is one of the wire format's adaptive
//!   thinking models ([`crate::ADAPTIVE_THINKING_MODELS`] by default). On those models thinking
//!   is off until the field is sent, and an effort alone gives no reasoning blocks
//!   (https://platform.claude.com/docs/en/build-with-claude/thinking). Other models get no
//!   `thinking` field: later models think without it, and earlier ones refuse `adaptive`. No
//!   `budget_tokens` is sent, since the models that take `adaptive` refuse or deprecate it.
//!   A request with [`Thinking::Off`] gets instead the value that turns thinking off on its model
//!   ([`crate::ThinkingOff`]): no field, `{"type": "disabled"}` or `{"type": "between_tools"}`.
//!   For a model with no such value it fails with [`CallError::Invalid`] before anything is
//!   written.
//! - `output_config.effort`, when the request sets an effort.
//!
//! A cache breakpoint becomes `cache_control: {"type": "ephemeral"}` on the block it follows
//! (https://platform.claude.com/docs/en/build-with-claude/prompt-caching): on a system block, or
//! on the last block of a message that is not a reasoning block.
//!
//! The API requires a text block to hold at least one character, so empty text parts and empty
//! system blocks are left out; a breakpoint on an empty system block goes on the block before it.
//! From API version `2026-10-21` a `document` block placed directly in an assistant message is
//! refused (https://platform.claude.com/docs/en/api/versioning), so the encoder fails such a
//! request with [`CallError::Invalid`] before it is sent.
//!
//! A reasoning block is sent back byte for byte, as the decoder stored it, when it came from the
//! same provider id (https://platform.claude.com/docs/en/build-with-claude/thinking). Reasoning
//! blocks from another provider are left out, since this API cannot read them. A message left
//! with no block to send is left out too: the API rejects an empty message and combines
//! consecutive messages with the same role.
//!
//! Tool arguments, tool schemas and reasoning blocks are JSON text. Each is checked to be one
//! JSON object before it is written, so a damaged value fails the call here with
//! [`CallError::Invalid`] instead of sending a body the API cannot parse.

use std::io::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use craft_chat::{CacheHint, CallError, Effort, FileKind, FileRef, FileSource, Head, Message, Opaque, Part, Request, Role, Thinking, ToolDef};
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::{AnthropicWire, MESSAGES_PATH, ThinkingOff};

/// The block types this API accepts back as reasoning.
const REASONING_TYPES: [&str; 2] = ["thinking", "redacted_thinking"];

const CACHE_CONTROL: &[u8] = br#","cache_control":{"type":"ephemeral"}"#;

/// The first API version that refuses a `document` block placed directly in an assistant message.
const DOCUMENTS_ONLY_FROM_USER: &str = "2026-10-21";

/// The media type of a document sent inline as text rather than as base64.
const PLAIN_TEXT: &str = "text/plain";

pub(crate) fn encode(wire: &AnthropicWire, request: &Request, body: &mut Vec<u8>) -> Result<Head, CallError> {
    // Checked first, so that a model whose thinking cannot be turned off fails before the
    // conversation is written.
    let thinking: &[u8] = match request.options.thinking {
        Thinking::Default if wire.adaptive_thinking.contains(&request.model) => br#","thinking":{"type":"adaptive"}"#,
        Thinking::Default => b"",
        Thinking::Off => match wire.thinking_off(&request.model) {
            Some(ThinkingOff::Omit) => b"",
            Some(ThinkingOff::Disabled) => br#","thinking":{"type":"disabled"}"#,
            Some(ThinkingOff::BetweenTools) => br#","thinking":{"type":"between_tools"}"#,
            None => return Err(invalid(&format!("thinking cannot be turned off for the model {:?}", request.model))),
        },
    };

    body.extend_from_slice(br#"{"model":"#);
    string(body, &request.model)?;
    let max_output = request.options.max_output.unwrap_or(wire.default_max_output);
    write!(body, r#","max_tokens":{max_output},"stream":true"#).map_err(|_| invalid("the request body could not be written"))?;

    // Empty system blocks are left out. A breakpoint on one goes on the block written before it,
    // which ends the same prefix. Each block is closed when the next one starts, so a later
    // breakpoint can still be added to it.
    let mut written = false;
    let mut cache = false;
    for block in &request.system {
        let breakpoint = block.cache == CacheHint::Breakpoint;
        if block.text.is_empty() {
            cache |= breakpoint && written;
            continue;
        }
        if written {
            close(body, cache);
            body.push(b',');
        } else {
            body.extend_from_slice(br#","system":["#);
        }
        body.extend_from_slice(br#"{"type":"text","text":"#);
        string(body, &block.text)?;
        written = true;
        cache = breakpoint;
    }
    if written {
        close(body, cache);
        body.push(b']');
    }

    body.extend_from_slice(br#","messages":["#);
    // A message left with no block to send is left out; the API combines the turns around it.
    for (i, message) in request.messages.iter().filter(|m| m.parts.iter().any(|part| sent(wire, part))).enumerate() {
        if i > 0 {
            body.push(b',');
        }
        self::message(wire, message, body)?;
    }
    body.push(b']');

    if !request.tools.is_empty() {
        body.extend_from_slice(br#","tools":["#);
        for (i, tool) in request.tools.iter().enumerate() {
            if i > 0 {
                body.push(b',');
            }
            self::tool(tool, body)?;
        }
        body.push(b']');
    }

    body.extend_from_slice(thinking);

    if let Some(effort) = request.options.effort {
        let effort = match effort {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
        };
        body.extend_from_slice(br#","output_config":{"effort":""#);
        body.extend_from_slice(effort.as_bytes());
        body.extend_from_slice(br#""}"#);
    }
    body.push(b'}');

    Ok(Head {
        path: MESSAGES_PATH.into(),
        headers: vec![
            ("content-type".into(), "application/json".into()),
            ("accept".into(), "text/event-stream".into()),
            ("anthropic-version".into(), wire.version.clone()),
        ],
    })
}

fn message(wire: &AnthropicWire, message: &Message, body: &mut Vec<u8>) -> Result<(), CallError> {
    body.extend_from_slice(match message.role {
        Role::User => br#"{"role":"user","content":["#,
        Role::Assistant => br#"{"role":"assistant","content":["#,
    });
    // The breakpoint goes on the last block written that is not a reasoning block.
    let cached = match message.cache {
        CacheHint::Breakpoint => message.parts.iter().rposition(|part| !matches!(part, Part::Opaque(_)) && sent(wire, part)),
        CacheHint::None => None,
    };
    let mut first = true;
    for (i, part) in message.parts.iter().enumerate() {
        if !sent(wire, part) {
            continue;
        }
        if message.role == Role::Assistant
            && wire.version.as_str() >= DOCUMENTS_ONLY_FROM_USER
            && matches!(part, Part::File(file) if file.kind == FileKind::Document)
        {
            return Err(invalid("a document can be sent only in a user message"));
        }
        if !first {
            body.push(b',');
        }
        first = false;
        self::part(part, cached == Some(i), body)?;
    }
    body.extend_from_slice(b"]}");
    Ok(())
}

/// Whether `part` is written: every part except empty text and reasoning from another provider.
fn sent(wire: &AnthropicWire, part: &Part) -> bool {
    match part {
        Part::Text(text) => !text.is_empty(),
        Part::Opaque(opaque) => opaque.provider() == wire.provider,
        Part::File(_) | Part::ToolCall { .. } | Part::ToolResult { .. } => true,
    }
}

fn part(part: &Part, cache: bool, body: &mut Vec<u8>) -> Result<(), CallError> {
    match part {
        Part::Text(text) => {
            body.extend_from_slice(br#"{"type":"text","text":"#);
            string(body, text)?;
        }
        Part::File(file) => self::file(file, body)?,
        Part::ToolCall { id, name, arguments } => {
            let input = if trim_json(arguments).is_empty() {
                "{}"
            } else {
                object(arguments).ok_or_else(|| invalid("a tool call's arguments are not a JSON object"))?
            };
            body.extend_from_slice(br#"{"type":"tool_use","id":"#);
            string(body, id)?;
            body.extend_from_slice(br#","name":"#);
            string(body, name)?;
            body.extend_from_slice(br#","input":"#);
            body.extend_from_slice(input.as_bytes());
        }
        Part::ToolResult { call_id, content, is_error } => {
            body.extend_from_slice(br#"{"type":"tool_result","tool_use_id":"#);
            string(body, call_id)?;
            body.extend_from_slice(br#","content":"#);
            string(body, content)?;
            if *is_error {
                body.extend_from_slice(br#","is_error":true"#);
            }
        }
        Part::Opaque(opaque) => {
            // A reasoning block is written whole and takes no breakpoint.
            body.extend_from_slice(reasoning(opaque)?.as_bytes());
            return Ok(());
        }
    }
    close(body, cache);
    Ok(())
}

/// Ends a block, with a breakpoint when `cache` is set.
fn close(body: &mut Vec<u8>, cache: bool) {
    if cache {
        body.extend_from_slice(CACHE_CONTROL);
    }
    body.push(b'}');
}

/// Writes an image or document block up to, not including, its closing brace.
fn file(file: &FileRef, body: &mut Vec<u8>) -> Result<(), CallError> {
    body.extend_from_slice(match file.kind {
        FileKind::Image => br#"{"type":"image","source":"#,
        FileKind::Document => br#"{"type":"document","source":"#,
    });
    match &file.source {
        FileSource::Uploaded(id) => {
            body.extend_from_slice(br#"{"type":"file","file_id":"#);
            string(body, id)?;
        }
        FileSource::Inline(bytes) if file.kind == FileKind::Document && is_plain_text(&file.media_type) => {
            validate_text_charset(&file.media_type, bytes)?;
            let text = std::str::from_utf8(bytes).map_err(|_| invalid("an inline text document is not UTF-8"))?;
            body.extend_from_slice(br#"{"type":"text","media_type":"text/plain","data":"#);
            string(body, text)?;
        }
        FileSource::Inline(bytes) => {
            body.extend_from_slice(br#"{"type":"base64","media_type":"#);
            string(body, &file.media_type)?;
            body.extend_from_slice(br#","data":""#);
            let len = base64::encoded_len(bytes.len(), true).ok_or_else(|| invalid("an inline file is too large to encode"))?;
            let start = body.len();
            body.resize(start + len, 0);
            let written = STANDARD
                .encode_slice(bytes, body.get_mut(start..).unwrap_or_default())
                .map_err(|_| invalid("an inline file could not be encoded"))?;
            body.truncate(start + written);
            body.push(b'"');
        }
    }
    body.push(b'}');
    Ok(())
}

/// Whether `media_type` is `text/plain`, with or without parameters such as a charset.
fn is_plain_text(media_type: &str) -> bool {
    media_type_parts(media_type).next().unwrap_or_default().trim_matches([' ', '\t']).eq_ignore_ascii_case(PLAIN_TEXT)
}

/// The parts of `media_type` between the semicolons outside quoted strings: the type, then each
/// parameter.
fn media_type_parts(media_type: &str) -> impl Iterator<Item = &str> {
    let mut quoted = false;
    let mut escaped = false;
    media_type.split(move |ch| {
        if escaped {
            escaped = false;
            return false;
        }
        match ch {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ';' if !quoted => return true,
            _ => {}
        }
        false
    })
}

/// Checks whether `text` is a nonempty token under RFC 9110, Section 5.6.2.
fn is_token(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

/// Checks whether `value` is a token or a nonempty quoted string with valid escapes.
fn is_parameter_value(value: &str) -> bool {
    let Some(quoted) = value.strip_prefix('"').and_then(|value| value.strip_suffix('"')) else {
        return is_token(value);
    };
    if quoted.is_empty() {
        return false;
    }
    let mut bytes = quoted.bytes();
    while let Some(byte) = bytes.next() {
        let valid = match byte {
            b'\\' => matches!(bytes.next(), Some(b'\t' | b' '..=b'~' | 0x80..=0xff)),
            b'\t' | b' '..=b'!' | b'#'..=b'[' | b']'..=b'~' | 0x80..=0xff => true,
            _ => false,
        };
        if !valid {
            return false;
        }
    }
    true
}

/// Checks the media type parameters of an inline text document and validates every declared
/// charset. UTF-8 is accepted, and US-ASCII is accepted when `bytes` are ASCII.
fn validate_text_charset(media_type: &str, bytes: &[u8]) -> Result<(), CallError> {
    let malformed = || invalid("an inline text document's media type has a malformed parameter");
    let mut requires_ascii = false;
    for parameter in media_type_parts(media_type).skip(1) {
        let parameter = parameter.trim_matches([' ', '\t']);
        if parameter.is_empty() {
            continue;
        }
        let (name, value) = parameter.split_once('=').ok_or_else(malformed)?;
        if !is_token(name) || !is_parameter_value(value) {
            return Err(malformed());
        }
        if !name.eq_ignore_ascii_case("charset") {
            continue;
        }
        if charset_matches(value, "us-ascii") {
            requires_ascii = true;
        } else if !charset_matches(value, "utf-8") && !charset_matches(value, "utf8") {
            return Err(invalid("an inline text document declares an unsupported charset"));
        }
    }
    if requires_ascii && !bytes.is_ascii() {
        return Err(invalid("an inline text document declares US-ASCII but contains non-ASCII bytes"));
    }
    Ok(())
}

/// Whether a parameter `value`, a token or a quoted string with `\` escapes, names `charset`,
/// compared without case.
fn charset_matches(value: &str, charset: &str) -> bool {
    let Some(quoted) = value.strip_prefix('"').and_then(|value| value.strip_suffix('"')) else {
        return value.eq_ignore_ascii_case(charset);
    };
    let mut bytes = quoted.bytes();
    for expected in charset.bytes() {
        let actual = match bytes.next() {
            Some(b'\\') => bytes.next(),
            byte => byte,
        };
        if !actual.is_some_and(|byte| byte.eq_ignore_ascii_case(&expected)) {
            return false;
        }
    }
    bytes.next().is_none()
}

fn tool(tool: &ToolDef, body: &mut Vec<u8>) -> Result<(), CallError> {
    let schema = object(&tool.schema).ok_or_else(|| invalid(&format!("the schema of the tool {:?} is not a JSON object", tool.name)))?;
    body.extend_from_slice(br#"{"name":"#);
    string(body, &tool.name)?;
    body.extend_from_slice(br#","description":"#);
    string(body, &tool.description)?;
    body.extend_from_slice(br#","input_schema":"#);
    body.extend_from_slice(schema.as_bytes());
    body.push(b'}');
    Ok(())
}

#[derive(Deserialize)]
struct Kind<'a> {
    #[serde(rename = "type", borrow)]
    kind: std::borrow::Cow<'a, str>,
}

/// The reasoning block's JSON text, checked to be one object of a reasoning type.
fn reasoning(opaque: &Opaque) -> Result<&str, CallError> {
    let fault = || invalid("a reasoning block is not one this API sent");
    let text = std::str::from_utf8(opaque.data()).map_err(|_| fault())?;
    let text = trim_json(text);
    // Serde also accepts a sequence for a struct. Retained blocks must be objects.
    if !text.starts_with('{') {
        return Err(fault());
    }
    let kind: Kind<'_> = serde_json::from_str(text).map_err(|_| fault())?;
    if !REASONING_TYPES.contains(&kind.kind.as_ref()) {
        return Err(fault());
    }
    Ok(text)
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
