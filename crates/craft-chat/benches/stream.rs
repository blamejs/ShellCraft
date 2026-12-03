//! Cost of decoding server-sent events and of streaming a reply through the transport.
//!
//! Run with `cargo bench -p craft-chat`. The decoder reads 64 MiB of text events, 4 KiB at a
//! time. The transport streams one reply of 100,000 text events of 64 bytes each from the
//! scripted server over an in-memory connection, on a current-thread runtime, so its figure is
//! the transport's own cost per event without a network. The upload sends a form with a 32 MiB
//! file, read from memory in 64 KiB pieces, to the scripted server the same way.

use std::error::Error;
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use craft_chat::http::{Body, Endpoint, HttpTransport, Limits};
use craft_chat::scripted::{Reply, ScriptedServer, ScriptedWire, StaticCredentials};
use craft_chat::{CredentialHandle, Event, EventStreamExt, Form, Head, Method, Options, Request, SessionKey, SseDecoder, Token};

const DECODE_BYTES: usize = 64 << 20;
const CHUNK: usize = 4 << 10;
const STREAM_EVENTS: usize = 100_000;
const UPLOAD_BYTES: usize = 32 << 20;

fn text_event() -> String {
    ScriptedWire::sse("text", &"x".repeat(64))
}

fn decode() -> Result<(), Box<dyn Error>> {
    let event = text_event();
    let stream: Vec<u8> = event.as_bytes().iter().copied().cycle().take(DECODE_BYTES).collect();
    let mut decoder = SseDecoder::new(1 << 20);
    let mut out = Vec::new();
    let mut events = 0usize;
    let start = Instant::now();
    for chunk in stream.chunks(CHUNK) {
        decoder.feed(black_box(chunk), &mut out)?;
        events += out.len();
        out.clear();
    }
    let secs = start.elapsed().as_secs_f64();
    let mib = (DECODE_BYTES >> 20) as f64;
    println!("{:<46} {:>6.0} MiB/s, {:>4.0} ns per event", "SseDecoder::feed, 4 KiB chunks", mib / secs, secs * 1e9 / events as f64);
    Ok(())
}

fn stream() -> Result<(), Box<dyn Error>> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        let mut chunks: Vec<String> = (0..STREAM_EVENTS).map(|_| text_event()).collect();
        chunks.push(ScriptedWire::sse("stop", "end_turn"));
        let server = ScriptedServer::new([Reply::stream(chunks)]);
        let credentials = StaticCredentials::new();
        credentials.set(CredentialHandle::new(1), Token::new("bench"));
        let transport = HttpTransport::new(tokio::runtime::Handle::current(), server.connector(), Limits::default());
        let request = Request {
            model: "bench".into(),
            system: Vec::new(),
            messages: Vec::new(),
            tools: Vec::new(),
            options: Options::default(),
            session: SessionKey::new("bench"),
            credential: CredentialHandle::new(1),
        };
        let start = Instant::now();
        let mut stream = transport.call(Endpoint::new("bench.invalid", 443), Arc::new(ScriptedWire), Arc::new(credentials), Arc::new(request));
        let mut texts = 0usize;
        while let Some(event) = stream.next_event().await {
            if let Event::Text(_) = event? {
                texts += 1;
            }
        }
        let secs = start.elapsed().as_secs_f64();
        assert_eq!(texts, STREAM_EVENTS);
        println!("{:<46} {:>6.0} ns per event", "HttpTransport, scripted server, 64-byte text", secs * 1e9 / texts as f64);
        Ok(())
    })
}

fn upload() -> Result<(), Box<dyn Error>> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        let file = vec![0x5a_u8; UPLOAD_BYTES];
        let server = ScriptedServer::new([Reply::refuse(200, "{}")]);
        let credentials = StaticCredentials::new();
        credentials.set(CredentialHandle::new(1), Token::new("bench"));
        let transport = HttpTransport::new(tokio::runtime::Handle::current(), server.connector(), Limits::default());
        let form = Form::new("file", "bench.bin", None, u64::try_from(file.len())?);
        let head = Head { path: "/upload".into(), headers: Vec::new() };
        let start = Instant::now();
        let body = Body::Form { form, file: Box::new(std::io::Cursor::new(file)) };
        let endpoint = Endpoint::new("bench.invalid", 443);
        transport.send(endpoint, Arc::new(ScriptedWire), Arc::new(credentials), CredentialHandle::new(1), Method::Post, head, body).await?;
        let secs = start.elapsed().as_secs_f64();
        let mib = (UPLOAD_BYTES >> 20) as f64;
        println!("{:<46} {:>6.0} MiB/s", "HttpTransport::send, 32 MiB form", mib / secs);
        Ok(())
    })
}

fn main() -> Result<(), Box<dyn Error>> {
    decode()?;
    decode()?;
    stream()?;
    stream()?;
    upload()?;
    upload()
}
