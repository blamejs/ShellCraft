//! Cost of encoding a long conversation and of decoding a streamed reply.
//!
//! Run with `cargo bench -p craft-chat-openai`. The encoder writes a conversation of about
//! 900 KB of JSON (200 messages of 4,000 characters, with a tool call and its result every tenth
//! message) into a buffer reused between calls. The decoder reads 100,000
//! `response.output_text.delta` events of 64 bytes of text each, 4 KiB at a time, through
//! `craft-chat`'s `SseDecoder`.

use std::error::Error;
use std::hint::black_box;
use std::time::Instant;

use craft_chat::{CacheHint, CredentialHandle, Message, Options, Part, Request, Role, SessionKey, SseDecoder, WireFormat as _};
use craft_chat_openai::OpenAiWire;

const MESSAGES: usize = 200;
const ENCODES: usize = 200;
const EVENTS: usize = 100_000;
const CHUNK: usize = 4 << 10;

fn conversation() -> Request {
    let text = "word ".repeat(800);
    let messages = (0..MESSAGES)
        .map(|i| {
            let role = if i % 2 == 0 { Role::User } else { Role::Assistant };
            let mut parts = vec![Part::Text(text.clone())];
            if i % 10 == 1 {
                parts.push(Part::ToolCall { id: format!("call{i}"), name: "read".into(), arguments: r#"{"path":"src/lib.rs"}"#.into() });
            } else if i % 10 == 2 {
                parts.push(Part::ToolResult { call_id: format!("call{}", i - 1), content: text.clone(), is_error: false });
            }
            Message { role, parts, cache: if i + 1 == MESSAGES { CacheHint::Breakpoint } else { CacheHint::None } }
        })
        .collect();
    Request {
        model: "bench".into(),
        system: Vec::new(),
        messages,
        tools: Vec::new(),
        options: Options::default(),
        session: SessionKey::new("bench"),
        credential: CredentialHandle::new(1),
    }
}

fn encode() -> Result<(), Box<dyn Error>> {
    let wire = OpenAiWire::new("bench");
    let request = conversation();
    let mut body = Vec::new();
    wire.encode(&request, &mut body)?;
    let size = body.len();
    let start = Instant::now();
    for _ in 0..ENCODES {
        body.clear();
        wire.encode(black_box(&request), &mut body)?;
    }
    let secs = start.elapsed().as_secs_f64();
    println!("{:<46} {:>6.0} KB, {:>6.3} ms per encode", "OpenAiWire::encode, reused buffer", size as f64 / 1000.0, secs * 1e3 / ENCODES as f64);
    Ok(())
}

fn decode() -> Result<(), Box<dyn Error>> {
    let event = format!(
        "event: response.output_text.delta\ndata: {{\"type\":\"response.output_text.delta\",\"item_id\":\"msg_1\",\"output_index\":0,\"content_index\":0,\"delta\":\"{}\"}}\n\n",
        "x".repeat(64)
    );
    let mut stream = String::from(
        "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[]}}\n\n",
    );
    for _ in 0..EVENTS {
        stream.push_str(&event);
    }
    let wire = OpenAiWire::new("bench");
    let mut decoder = wire.decoder();
    let mut sse = SseDecoder::new(1 << 20);
    let mut sse_events = Vec::new();
    let mut events = Vec::new();
    let mut texts = 0usize;
    let start = Instant::now();
    for chunk in stream.as_bytes().chunks(CHUNK) {
        sse.feed(black_box(chunk), &mut sse_events)?;
        for e in sse_events.drain(..) {
            decoder.decode(&e, &mut events)?;
        }
        texts += events.len();
        events.clear();
    }
    let secs = start.elapsed().as_secs_f64();
    assert_eq!(texts, EVENTS);
    println!("{:<46} {:>6.0} ns per event", "SseDecoder and OpenAiDecoder, 64-byte text", secs * 1e9 / texts as f64);
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    encode()?;
    encode()?;
    decode()?;
    decode()
}
