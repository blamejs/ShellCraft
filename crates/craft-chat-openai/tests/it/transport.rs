//! The wire format through `craft-chat`'s HTTP transport and its scripted provider server, under
//! a paused Tokio clock.

use std::sync::Arc;

use craft_chat::http::{Endpoint, HttpTransport, Limits};
use craft_chat::scripted::{Reply, ScriptedServer, StaticCredentials};
use craft_chat::{CallError, CredentialHandle, Event, EventStream, EventStreamExt, LimitKind, Part, Token};
use craft_chat_openai::RESPONSES_PATH;

use crate::support::{self, ERROR, RATE_LIMIT, TOOLS, request, user};

async fn drain(stream: &mut (impl EventStream + ?Sized)) -> (Vec<Event>, Option<CallError>) {
    let mut events = Vec::new();
    while let Some(next) = stream.next_event().await {
        match next {
            Ok(event) => events.push(event),
            Err(error) => return (events, Some(error)),
        }
    }
    (events, None)
}

fn call(server: &ScriptedServer) -> impl EventStream {
    let credentials = StaticCredentials::new();
    credentials.set(CredentialHandle::new(3), Token::new("token-1"));
    let transport = HttpTransport::new(tokio::runtime::Handle::current(), server.connector(), Limits::default());
    let request = request(vec![user(vec![Part::Text("list the tests".into())])]);
    transport.call(Endpoint::new("provider.invalid", 443), Arc::new(support::wire()), Arc::new(credentials), Arc::new(request))
}

#[tokio::test(start_paused = true)]
async fn a_streamed_reply_arrives_as_the_decoder_reads_it() {
    // Seven-byte pieces split lines, escapes and multi-byte characters.
    let chunks: Vec<Vec<u8>> = TOOLS.as_bytes().chunks(7).map(<[u8]>::to_vec).collect();
    let server = ScriptedServer::new([Reply::stream(chunks)
        .header("date", "Wed, 02 Dec 2026 10:00:00 GMT")
        .header("x-ratelimit-limit-requests", "60")
        .header("x-ratelimit-remaining-requests", "59")
        .header("x-ratelimit-reset-requests", "1s")]);
    let (events, error) = drain(&mut call(&server)).await;
    assert_eq!(error, None);
    let (expected, _) = support::decode(TOOLS);
    let (readings, rest): (Vec<Event>, Vec<Event>) = events.into_iter().partition(|e| matches!(e, Event::Reading(_)));
    assert_eq!(rest, expected);
    assert_eq!(readings.len(), 1, "the rate-limit headers of the reply give no reading");

    let seen = server.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, RESPONSES_PATH);
    assert_eq!(seen[0].header("authorization"), Some("Bearer token-1"));
    assert_eq!(seen[0].header("accept"), Some("text/event-stream"));
    let body: serde_json::Value = serde_json::from_slice(&seen[0].body).unwrap();
    assert_eq!(body["input"][0]["content"][0]["text"], "list the tests");
}

#[tokio::test(start_paused = true)]
async fn a_refused_call_reports_its_readings_then_its_limit() {
    let server = ScriptedServer::new([Reply::refuse(429, RATE_LIMIT)
        .header("content-type", "application/json")
        .header("retry-after", "20")
        .header("date", "Wed, 02 Dec 2026 10:00:00 GMT")
        .header("x-ratelimit-limit-tokens", "90000")
        .header("x-ratelimit-remaining-tokens", "0")]);
    let (events, error) = drain(&mut call(&server)).await;
    assert!(matches!(events.as_slice(), [Event::Reading(r)] if r.left().is_empty()), "{events:?}");
    let Some(CallError::Limited(limit)) = error else { panic!("not a limit: {error:?}") };
    assert_eq!(limit.kind(), LimitKind::Brief);
}

#[tokio::test(start_paused = true)]
async fn an_error_after_text_is_not_sent_again() {
    let server = ScriptedServer::new([Reply::stream(vec![ERROR.as_bytes().to_vec()])]);
    let (events, error) = drain(&mut call(&server)).await;
    assert_eq!(events, [Event::Text("Partial".into())]);
    assert!(matches!(error, Some(CallError::BrokeAfterOutput(_))), "{error:?}");
}
