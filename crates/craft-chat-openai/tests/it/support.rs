//! Helpers shared by the tests: the fixtures, a decoder run over a whole stream, and requests.

use craft_chat::{CacheHint, CallError, CredentialHandle, Event, Message, Options, Part, Request, Role, SessionKey, SseDecoder, WireFormat as _};
use craft_chat_openai::OpenAiWire;

pub const PROVIDER: &str = "openai-test";

pub const TEXT: &str = include_str!("../fixtures/text.sse");
pub const TOOLS: &str = include_str!("../fixtures/tools.sse");
pub const REFUSAL: &str = include_str!("../fixtures/refusal.sse");
pub const INCOMPLETE: &str = include_str!("../fixtures/incomplete.sse");
pub const FAILED: &str = include_str!("../fixtures/failed.sse");
pub const ERROR: &str = include_str!("../fixtures/error.sse");
pub const UNKNOWN: &str = include_str!("../fixtures/unknown.sse");

pub const RATE_LIMIT: &str = include_str!("../fixtures/rate-limit.json");
pub const USAGE_LIMIT: &str = include_str!("../fixtures/usage-limit.json");
pub const SPEND_LIMIT: &str = include_str!("../fixtures/spend-limit.json");
pub const UNSUPPORTED: &str = include_str!("../fixtures/unsupported.json");
pub const ADMISSION: &str = include_str!("../fixtures/admission.json");
pub const FILE_GONE: &str = include_str!("../fixtures/file-gone.json");
pub const OVERLOADED: &str = include_str!("../fixtures/overloaded.json");

pub fn wire() -> OpenAiWire {
    OpenAiWire::new(PROVIDER)
}

/// The events of `stream`, fed `size` bytes at a time, and the error that ended it, if any.
/// Events decoded before an error are kept.
pub fn decode_in(stream: &[u8], size: usize) -> (Vec<Event>, Option<CallError>) {
    let mut sse = SseDecoder::new(1 << 20);
    let mut decoder = wire().decoder();
    let mut sse_events = Vec::new();
    let mut events = Vec::new();
    for chunk in stream.chunks(size.max(1)) {
        // As in the transport, the events completed before a failure are decoded first.
        let fed = sse.feed(chunk, &mut sse_events);
        for event in sse_events.drain(..) {
            let decoded = decoder.decode(&event, &mut events);
            // As in the transport, the reply ends at its stop.
            if let Some(stop) = events.iter().position(|e| matches!(e, Event::Stop(_))) {
                events.truncate(stop + 1);
                return (events, None);
            }
            if let Err(error) = decoded {
                return (events, Some(error));
            }
        }
        if fed.is_err() {
            return (events, Some(CallError::Transport(craft_chat::Fault::Malformed)));
        }
    }
    (events, None)
}

/// The events of `stream` decoded whole.
pub fn decode(stream: &str) -> (Vec<Event>, Option<CallError>) {
    decode_in(stream.as_bytes(), stream.len())
}

/// One server-sent event holding `data`.
pub fn frame(data: &str) -> String {
    format!("data: {data}\n\n")
}

pub fn user(parts: Vec<Part>) -> Message {
    Message { role: Role::User, parts, cache: CacheHint::None }
}

pub fn assistant(parts: Vec<Part>) -> Message {
    Message { role: Role::Assistant, parts, cache: CacheHint::None }
}

pub fn request(messages: Vec<Message>) -> Request {
    Request {
        model: "model-a".into(),
        system: Vec::new(),
        messages,
        tools: Vec::new(),
        options: Options::default(),
        session: SessionKey::new("conversation-1"),
        credential: CredentialHandle::new(3),
    }
}

/// The encoded body of `request` for `wire`, parsed as JSON.
pub fn body_with(wire: &OpenAiWire, request: &Request) -> serde_json::Value {
    let mut body = Vec::new();
    wire.encode(request, &mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}

/// The encoded body of `request`, parsed as JSON.
pub fn body(request: &Request) -> serde_json::Value {
    body_with(&wire(), request)
}
