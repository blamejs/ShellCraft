//! Helpers shared by the tests: the fixtures, a decoder run over a whole stream, and requests.

use craft_chat::{CacheHint, CallError, CredentialHandle, Event, Message, Options, Part, Request, Role, SessionKey, SseDecoder, WireFormat as _};
use craft_chat_anthropic::AnthropicWire;

pub const PROVIDER: &str = "anthropic-test";

pub const TEXT: &str = include_str!("../fixtures/text.sse");
pub const TOOLS: &str = include_str!("../fixtures/tools.sse");
pub const REDACTED: &str = include_str!("../fixtures/redacted.sse");
pub const ERROR: &str = include_str!("../fixtures/error.sse");
pub const UNKNOWN: &str = include_str!("../fixtures/unknown.sse");

pub const RATE_LIMIT: &str = include_str!("../fixtures/rate-limit.json");
pub const SPEND_CAP: &str = include_str!("../fixtures/spend-cap.json");
pub const FILE_GONE: &str = include_str!("../fixtures/file-gone.json");
pub const INVALID: &str = include_str!("../fixtures/invalid.json");
pub const OVERLOADED: &str = include_str!("../fixtures/overloaded.json");
pub const UPLOADED: &str = include_str!("../fixtures/uploaded.json");
pub const DELETED: &str = include_str!("../fixtures/deleted.json");

pub fn wire() -> AnthropicWire {
    AnthropicWire::new(PROVIDER)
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
            // As in the transport, the reply ends at its stop; a stop decoded with an error is dropped.
            if let Err(error) = decoded {
                events.retain(|event| !matches!(event, Event::Stop(_)));
                return (events, Some(error));
            }
            if let Some(stop) = events.iter().position(|e| matches!(e, Event::Stop(_))) {
                events.truncate(stop + 1);
                return (events, None);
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

pub fn user(parts: Vec<Part>) -> Message {
    Message { role: Role::User, parts, cache: CacheHint::None }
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

/// The encoded body of `request`, parsed as JSON.
pub fn body(request: &Request) -> serde_json::Value {
    let mut body = Vec::new();
    wire().encode(request, &mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}
