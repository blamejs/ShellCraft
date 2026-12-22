#![no_main]

use craft_chat::{CallError, Event, Fault, Message, Part, Request, Role, SseDecoder, WireFormat as _};
use craft_chat_anthropic::AnthropicWire;
use libfuzzer_sys::fuzz_target;

const LIMIT: usize = 4096;

/// The events of `data` fed `size` bytes at a time, up to the stop or the first error.
fn decode(wire: &AnthropicWire, data: &[u8], size: usize) -> (Vec<Event>, Option<CallError>) {
    let mut sse = SseDecoder::new(LIMIT);
    let mut decoder = wire.decoder();
    let mut sse_events = Vec::new();
    let mut events = Vec::new();
    for chunk in data.chunks(size) {
        let fed = sse.feed(chunk, &mut sse_events);
        for event in sse_events.drain(..) {
            let decoded = decoder.decode(&event, &mut events);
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
            return (events, Some(CallError::Transport(Fault::Malformed)));
        }
    }
    (events, None)
}

// Any bytes decode to the same events, and the same error, however they are split, and every
// reasoning block decoded can be sent back. The first byte picks the split size.
fuzz_target!(|data: &[u8]| {
    let Some((&size, stream)) = data.split_first() else { return };
    let wire = AnthropicWire::new("fuzz");
    let whole = decode(&wire, stream, stream.len().max(1));
    assert_eq!(decode(&wire, stream, usize::from(size).max(1)), whole);
    for event in &whole.0 {
        if let Event::Opaque(opaque) = event {
            let request = Request {
                model: "fuzz".into(),
                system: Vec::new(),
                messages: vec![Message { role: Role::Assistant, parts: vec![Part::Opaque(opaque.clone())], cache: Default::default() }],
                tools: Vec::new(),
                options: Default::default(),
                session: craft_chat::SessionKey::new("fuzz"),
                credential: craft_chat::CredentialHandle::new(1),
            };
            assert!(wire.encode(&request, &mut Vec::new()).is_ok());
        }
    }
});
