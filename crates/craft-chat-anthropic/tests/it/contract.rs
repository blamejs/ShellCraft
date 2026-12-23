//! The contract fixtures decode into the events the streaming page describes, and the reasoning
//! blocks they carry go back unchanged in the next request.

use craft_chat::{CallError, Event, Fault, Message, Part, Role, SseEvent, StopReason, TokenUsage, WireFormat as _};
use craft_chat_anthropic::decode::{MAX_OPEN_BLOCKS, MAX_REASONING};

use crate::support::{self, ERROR, PROVIDER, REDACTED, TEXT, TOOLS, UNKNOWN};

fn text(events: &[Event]) -> String {
    events.iter().filter_map(|e| if let Event::Text(t) = e { Some(t.as_str()) } else { None }).collect()
}

fn last_usage(events: &[Event]) -> TokenUsage {
    events.iter().rev().find_map(|e| if let Event::Usage(u) = e { Some(*u) } else { None }).unwrap()
}

fn opaque(events: &[Event]) -> Vec<&craft_chat::Opaque> {
    events.iter().filter_map(|e| if let Event::Opaque(o) = e { Some(o) } else { None }).collect()
}

#[test]
fn a_text_reply_yields_its_text_usage_and_stop() {
    let (events, error) = support::decode(TEXT);
    assert_eq!(error, None);
    assert_eq!(text(&events), "The build passed: caf\u{e9} \u{1f600}.");
    let usage = last_usage(&events);
    assert_eq!((usage.input, usage.cache_read, usage.cache_write), (40, 1200, 0), "the input counts of message_start are lost");
    assert_eq!(usage.output, 9, "the cumulative output count of message_delta does not replace the first one");
    assert_eq!(events.last(), Some(&Event::Stop(StopReason::EndTurn)));
}

#[test]
fn a_tool_call_streams_its_arguments_and_ends() {
    let (events, error) = support::decode(TOOLS);
    assert_eq!(error, None);
    let start = events.iter().position(|e| matches!(e, Event::ToolCallStart { index: 2, id, name } if id == "toolu_fixture_1" && name == "list"));
    let end = events.iter().position(|e| *e == Event::ToolCallEnd { index: 2 });
    let (Some(start), Some(end)) = (start, end) else { panic!("the tool call has no start or no end: {events:?}") };
    let arguments: String = events
        .get(start..end)
        .unwrap()
        .iter()
        .filter_map(|e| if let Event::ToolArguments { index: 2, delta } = e { Some(delta.as_str()) } else { None })
        .collect();
    let arguments: serde_json::Value = serde_json::from_str(&arguments).unwrap();
    assert_eq!(arguments["path"], "tests/it");
    assert_eq!(text(&events), "Listing the folder.", "the text a block starts with is lost");
    assert_eq!(events.last(), Some(&Event::Stop(StopReason::ToolUse)));
}

#[test]
fn a_thinking_block_is_kept_whole_with_its_signature() {
    let (events, _) = support::decode(TOOLS);
    let blocks = opaque(&events);
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].provider(), PROVIDER);
    let block: serde_json::Value = serde_json::from_slice(blocks[0].data()).unwrap();
    assert_eq!(block["type"], "thinking");
    assert_eq!(block["thinking"], "The tests live in tests/it, so list that folder first.\n\"quoted\"");
    assert_eq!(block["signature"], "c2lnbmF0dXJlLWZpeHR1cmU=");
    let thinking_at = events.iter().position(|e| matches!(e, Event::Opaque(_))).unwrap();
    let text_at = events.iter().position(|e| matches!(e, Event::Text(_))).unwrap();
    assert!(thinking_at < text_at, "the reasoning block does not keep its place before the text");
}

#[test]
fn reasoning_blocks_go_back_byte_for_byte() {
    for stream in [TOOLS, REDACTED] {
        let (events, _) = support::decode(stream);
        let blocks = opaque(&events);
        assert!(!blocks.is_empty());
        let mut parts: Vec<Part> = blocks.iter().map(|&o| Part::Opaque(o.clone())).collect();
        parts.push(Part::Text("Earlier reply.".into()));
        let request = support::request(vec![Message { role: Role::Assistant, parts, cache: Default::default() }]);
        let mut body = Vec::new();
        support::wire().encode(&request, &mut body).unwrap();
        for block in blocks {
            assert!(body.windows(block.data().len()).any(|w| w == block.data()), "a reasoning block changed on its way back");
        }
    }
}

#[test]
fn a_redacted_block_keeps_the_object_the_provider_sent() {
    let (events, error) = support::decode(REDACTED);
    assert_eq!(error, None);
    let blocks = opaque(&events);
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].data(), br#"{"type": "redacted_thinking", "data": "ZW5jcnlwdGVkLW5vdGVz"}"#);
    assert_eq!(events.last(), Some(&Event::Stop(StopReason::MaxOutput)));
}

#[test]
fn an_error_event_ends_the_reply_after_the_text_before_it() {
    let (events, error) = support::decode(ERROR);
    assert_eq!(text(&events), "Partial");
    assert_eq!(error, Some(CallError::Transport(Fault::Provider)));
}

#[test]
fn unknown_events_blocks_and_deltas_are_skipped() {
    let (events, error) = support::decode(UNKNOWN);
    assert_eq!(error, None);
    assert_eq!(text(&events), "Found it.");
    assert!(!events.iter().any(|e| matches!(e, Event::ToolCallStart { .. } | Event::ToolArguments { .. })), "a server tool block became a tool call");
    assert_eq!(events.last(), Some(&Event::Stop(StopReason::Other("pause_turn".into()))));
}

fn sse(data: &str) -> SseEvent {
    SseEvent { event: String::new(), data: data.into() }
}

fn feed(events: &[&str]) -> Result<Vec<Event>, CallError> {
    let mut decoder = support::wire().decoder();
    let mut out = Vec::new();
    for data in events {
        decoder.decode(&sse(data), &mut out)?;
    }
    Ok(out)
}

#[test]
fn the_reasoning_count_is_read_and_kept_when_a_later_count_leaves_it_out() {
    let start = r#"{"type":"message_start","message":{"usage":{"input_tokens":5,"output_tokens":1}}}"#;
    let reported = 70;
    let delta = format!(
        r#"{{"type":"message_delta","delta":{{"stop_reason":null}},"usage":{{"output_tokens":90,"output_tokens_details":{{"thinking_tokens":{reported}}}}}}}"#
    );
    let later = r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":95}}"#;
    let events = feed(&[start, &delta]).unwrap();
    assert_eq!(last_usage(&events).reasoning, reported, "the reasoning count differs from the reported count");
    let events = feed(&[start, &delta, later]).unwrap();
    assert_eq!(last_usage(&events).reasoning, reported, "a count without details reset the reasoning count");
}

const TEXT_START: &str = r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#;

#[test]
fn a_delta_or_stop_for_a_block_that_is_not_open_fails() {
    for data in [r#"{"type":"content_block_delta","index":5,"delta":{"type":"text_delta","text":"x"}}"#, r#"{"type":"content_block_stop","index":5}"#]
    {
        assert_eq!(feed(&[TEXT_START, data]), Err(CallError::Transport(Fault::Malformed)), "{data}");
    }
    assert_eq!(feed(&[TEXT_START, TEXT_START]), Err(CallError::Transport(Fault::Malformed)), "a block index opened twice");
}

#[test]
fn a_delta_that_does_not_fit_its_block_fails() {
    let thinking = r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"x"}}"#;
    assert_eq!(feed(&[TEXT_START, thinking]), Err(CallError::Transport(Fault::Malformed)));
}

#[test]
fn a_reply_that_stops_with_a_block_open_or_no_reason_fails() {
    let delta = r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#;
    let stop = r#"{"type":"message_stop"}"#;
    assert_eq!(feed(&[TEXT_START, delta, stop]), Err(CallError::Transport(Fault::Malformed)), "a block left open");
    assert_eq!(feed(&[stop]), Err(CallError::Transport(Fault::Malformed)), "no stop reason");
}

#[test]
fn a_tool_call_that_arrives_whole_keeps_its_input() {
    let start = r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t1","name":"read","input":{"path":"a.rs"}}}"#;
    let events = feed(&[start, r#"{"type":"content_block_stop","index":0}"#]).unwrap();
    let arguments: String =
        events.iter().filter_map(|e| if let Event::ToolArguments { delta, .. } = e { Some(delta.as_str()) } else { None }).collect();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&arguments).unwrap()["path"], "a.rs");
    assert_eq!(events.last(), Some(&Event::ToolCallEnd { index: 0 }));
}

fn tool_arguments(events: &[Event]) -> serde_json::Value {
    let arguments: String =
        events.iter().filter_map(|e| if let Event::ToolArguments { delta, .. } = e { Some(delta.as_str()) } else { None }).collect();
    serde_json::from_str(&arguments).unwrap_or_else(|_| panic!("the arguments {arguments:?} are not JSON: {events:?}"))
}

const EMPTY_DELTA: &str = r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":""}}"#;
const TOOL_STOP: &str = r#"{"type":"content_block_stop","index":0}"#;

// The streaming page's tool_use example starts the block with `"input":{}` and sends an empty
// `partial_json` before the first piece of JSON, and the final `tool_use.input` is always an object
// (https://platform.claude.com/docs/en/build-with-claude/streaming).
#[test]
fn an_empty_delta_keeps_the_input_a_tool_call_starts_with() {
    let start = r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t1","name":"read","input":{"path":"a.rs"}}}"#;
    let events = feed(&[start, EMPTY_DELTA, TOOL_STOP]).unwrap();
    assert_eq!(tool_arguments(&events)["path"], "a.rs", "an empty delta dropped the starting input");
    let blank = r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":" \t\r\n"}}"#;
    let events = feed(&[start, blank, TOOL_STOP]).unwrap();
    assert_eq!(tool_arguments(&events)["path"], "a.rs", "a blank delta changed the starting input");
    assert_eq!(events.last(), Some(&Event::ToolCallEnd { index: 0 }));
}

// JSON white space is the space, tab, line feed and carriage return only (RFC 8259, section 2).
#[test]
fn a_delta_of_other_white_space_is_not_replaced_by_the_starting_input() {
    let start = r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t1","name":"now","input":{}}}"#;
    for (escape, sent) in [("\\u00a0", "\u{a0}"), ("\\u000b", "\u{b}"), ("\\u2003", "\u{2003}")] {
        let delta = format!(r#"{{"type":"content_block_delta","index":0,"delta":{{"type":"input_json_delta","partial_json":"{escape}"}}}}"#);
        let events = feed(&[start, &delta, TOOL_STOP]).unwrap();
        let arguments: Vec<&Event> = events.iter().filter(|e| matches!(e, Event::ToolArguments { .. })).collect();
        assert_eq!(arguments, [&Event::ToolArguments { index: 0, delta: sent.into() }], "{escape}");
    }
}

#[test]
fn a_tool_call_without_arguments_ends_with_an_empty_object() {
    let start = r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t1","name":"now","input":{}}}"#;
    for events in [vec![start, TOOL_STOP], vec![start, EMPTY_DELTA, TOOL_STOP]] {
        let events = feed(&events).unwrap();
        assert_eq!(tool_arguments(&events), serde_json::json!({}), "{events:?}");
        assert_eq!(events.last(), Some(&Event::ToolCallEnd { index: 0 }));
    }
}

#[test]
fn a_reasoning_block_over_the_limit_fails() {
    let start = r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#;
    let big = format!(
        r#"{{"type":"content_block_delta","index":0,"delta":{{"type":"thinking_delta","thinking":"{}"}}}}"#,
        "x".repeat(MAX_REASONING / 2 + 1)
    );
    assert_eq!(feed(&[start, big.as_str()]).map(|_| ()), Ok(()), "half the limit is refused");
    assert_eq!(feed(&[start, big.as_str(), big.as_str()]), Err(CallError::Transport(Fault::Malformed)));
}

#[test]
fn a_reasoning_block_whose_json_text_is_over_the_limit_fails() {
    // Every ASCII character, the control characters, `"` and `\` that JSON escapes included, and
    // some longer ones that it does not escape.
    let mix: String = ('\0'..='\x7f').chain("\u{85}\u{a0}\u{e9}\u{2028}\u{2029}\u{1f600}".chars()).collect();
    let inside = |text: &str| serde_json::to_string(text).unwrap().trim_matches('"').to_owned();
    // The mix ends in a character that is no quote, so only the string's own quotes are trimmed.
    let mix = inside(&mix);
    let start = r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#;
    let delta =
        |kind: &str, field: &str, text: &str| format!(r#"{{"type":"content_block_delta","index":0,"delta":{{"type":"{kind}","{field}":"{text}"}}}}"#);
    let stop = r#"{"type":"content_block_stop","index":0}"#;
    let room = MAX_REASONING - r#"{"type":"thinking","thinking":"","signature":""}"#.len() - mix.len();
    let thinking = delta("thinking_delta", "thinking", &format!("{}{}", mix.repeat(room / mix.len()), "x".repeat(room % mix.len())));
    let signature = delta("signature_delta", "signature", &mix);

    let events = feed(&[start, thinking.as_str(), signature.as_str(), stop]).unwrap();
    assert_eq!(opaque(&events).first().map(|o| o.data().len()), Some(MAX_REASONING), "the kept block's JSON text is not at the limit");
    for one_more in [delta("thinking_delta", "thinking", "x"), delta("signature_delta", "signature", "x")] {
        let over = [start, thinking.as_str(), signature.as_str(), one_more.as_str()];
        assert_eq!(feed(&over), Err(CallError::Transport(Fault::Malformed)), "a delta past the limit is kept: {one_more}");
    }
}

fn text_start(index: usize) -> String {
    format!(r#"{{"type":"content_block_start","index":{index},"content_block":{{"type":"text","text":""}}}}"#)
}

#[test]
fn more_than_the_most_open_blocks_fails() {
    let starts: Vec<String> = (0..MAX_OPEN_BLOCKS).map(text_start).collect();
    let mut events: Vec<&str> = starts.iter().map(String::as_str).collect();
    assert_eq!(feed(&events).map(|_| ()), Ok(()), "the most open blocks are refused");
    let one_more = text_start(MAX_OPEN_BLOCKS);
    events.push(&one_more);
    assert_eq!(feed(&events), Err(CallError::Transport(Fault::Malformed)), "a block past the most open blocks is accepted");
}

#[test]
fn a_thinking_block_that_starts_over_the_limit_fails() {
    let start = |thinking: usize, signature: usize| {
        format!(
            r#"{{"type":"content_block_start","index":0,"content_block":{{"type":"thinking","thinking":"{}","signature":"{}"}}}}"#,
            "x".repeat(thinking),
            "s".repeat(signature)
        )
    };
    let frame = r#"{"type":"thinking","thinking":"","signature":""}"#.len();
    let room = MAX_REASONING - frame;
    assert_eq!(feed(&[start(room - 8, 8).as_str()]).map(|_| ()), Ok(()), "a block at the limit is refused");
    assert_eq!(feed(&[start(room - 8, 9).as_str()]), Err(CallError::Transport(Fault::Malformed)), "the signature is not counted");
    assert_eq!(feed(&[start(room + 1, 0).as_str()]), Err(CallError::Transport(Fault::Malformed)), "the frame is not counted");
}

#[test]
fn a_thinking_block_is_measured_by_its_json_text() {
    let frame = r#"{"type":"thinking","thinking":"","signature":""}"#.len();
    let start = |thinking: &str| {
        format!(r#"{{"type":"content_block_start","index":0,"content_block":{{"type":"thinking","thinking":"{thinking}","signature":""}}}}"#)
    };
    let stop = r#"{"type":"content_block_stop","index":0}"#;
    // U+0001 is one byte of the block's text and six bytes of its JSON text.
    let controls = "\\u0001".repeat((MAX_REASONING - frame) / 6);
    let fill = "x".repeat((MAX_REASONING - frame) % 6);
    let at_limit = start(&format!("{controls}{fill}"));
    let events = feed(&[at_limit.as_str(), stop]).unwrap();
    assert_eq!(opaque(&events).first().map(|o| o.data().len()), Some(MAX_REASONING), "the kept block's JSON text is not at the limit");
    let over = start(&format!("{controls}{fill}x"));
    assert_eq!(feed(&[over.as_str()]), Err(CallError::Transport(Fault::Malformed)), "a block whose JSON text is over the limit is kept");

    let empty = start("");
    let delta = format!(
        r#"{{"type":"content_block_delta","index":0,"delta":{{"type":"thinking_delta","thinking":"{}"}}}}"#,
        "\\u0001".repeat(MAX_REASONING / 6 + 1)
    );
    assert_eq!(feed(&[empty.as_str(), delta.as_str()]), Err(CallError::Transport(Fault::Malformed)), "escaped deltas are not counted");
}

#[test]
fn a_redacted_block_over_the_limit_fails() {
    let start = |data: usize| {
        format!(r#"{{"type":"content_block_start","index":0,"content_block":{{"type":"redacted_thinking","data":"{}"}}}}"#, "A".repeat(data))
    };
    let frame = r#"{"type":"redacted_thinking","data":""}"#.len();
    assert_eq!(feed(&[start(MAX_REASONING - frame).as_str()]).map(|_| ()), Ok(()), "a block at the limit is refused");
    assert_eq!(feed(&[start(MAX_REASONING - frame + 1).as_str()]), Err(CallError::Transport(Fault::Malformed)));
}
