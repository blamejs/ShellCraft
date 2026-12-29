//! The decoder against the hand-written fixtures and against streams that break its rules.

use craft_chat::{CallError, Event, Fault, LimitKind, StopReason, TokenUsage};
use craft_chat_openai::decode::{MAX_KEPT, MAX_OPEN_ITEMS};

use crate::support::{self, ERROR, FAILED, INCOMPLETE, PROVIDER, REFUSAL, TEXT, TOOLS, UNKNOWN, frame};

const MALFORMED: CallError = CallError::Transport(Fault::Malformed);

fn text(events: &[Event]) -> String {
    events.iter().filter_map(|e| if let Event::Text(t) = e { Some(t.as_str()) } else { None }).collect()
}

fn usage(events: &[Event]) -> Option<TokenUsage> {
    events.iter().rev().find_map(|e| if let Event::Usage(u) = e { Some(*u) } else { None })
}

#[test]
fn text_arrives_once_and_cached_tokens_are_not_counted_as_uncached() {
    let (events, error) = support::decode(TEXT);
    assert_eq!(error, None);
    assert_eq!(text(&events), "The tests live in tests/it, café ✓.", "the done events repeat the text");
    let usage = usage(&events).unwrap();
    assert_eq!((usage.input, usage.cache_read), (276, 1024), "input_tokens counts the cached tokens as well");
    assert_eq!(usage.input_total(), 1300);
    assert_eq!(events.last(), Some(&Event::Stop(StopReason::EndTurn)));
}

#[test]
fn a_reasoning_item_is_kept_as_its_done_event_carries_it() {
    let (events, error) = support::decode(TOOLS);
    assert_eq!(error, None);
    let opaque: Vec<_> = events.iter().filter_map(|e| if let Event::Opaque(o) = e { Some(o) } else { None }).collect();
    assert_eq!(opaque[0].provider(), PROVIDER);
    let item: serde_json::Value = serde_json::from_slice(opaque[0].data()).unwrap();
    assert_eq!(item["encrypted_content"], "ZW5jcnlwdGVkLXJlYXNvbmluZy1maXh0dXJl", "the encrypted content of the done event is lost");
    assert_eq!(item["summary"][0]["text"], "Looking for the test folder.");
    assert!(!text(&events).contains("Looking"), "the reasoning summary is shown as reply text");
}

#[test]
fn a_message_with_a_phase_is_kept_after_its_text() {
    let (events, error) = support::decode(TOOLS);
    assert_eq!(error, None);
    let opaque: Vec<_> = events.iter().filter_map(|e| if let Event::Opaque(o) = e { Some(o) } else { None }).collect();
    assert_eq!(opaque.len(), 2, "{events:?}");
    let item: serde_json::Value = serde_json::from_slice(opaque[1].data()).unwrap();
    assert_eq!((&item["type"], &item["phase"]), (&serde_json::json!("message"), &serde_json::json!("commentary")), "the phase is lost");
    let text_at = events.iter().position(|e| e == &Event::Text("Reading the test entry point.".into()));
    let kept_at = events.iter().position(|e| matches!(e, Event::Opaque(o) if std::ptr::eq(o, opaque[1])));
    assert!(text_at < kept_at && text_at.is_some(), "the text is not shown, or not before its item");

    let (events, _) = support::decode(TEXT);
    assert!(!events.iter().any(|e| matches!(e, Event::Opaque(_))), "a message without a phase is kept");
}

#[test]
fn a_function_call_streams_its_arguments_and_stops_for_tool_use() {
    let (events, error) = support::decode(TOOLS);
    assert_eq!(error, None);
    let start = events.iter().position(|e| matches!(e, Event::ToolCallStart { id, name, .. } if id == "call_fixture02" && name == "read_file"));
    let end = events.iter().position(|e| matches!(e, Event::ToolCallEnd { .. }));
    assert!(start < end && start.is_some(), "{events:?}");
    let arguments: String =
        events.iter().filter_map(|e| if let Event::ToolArguments { delta, .. } = e { Some(delta.as_str()) } else { None }).collect();
    assert_eq!(arguments, r#"{"path":"tests/it/main.rs"}"#, "the arguments are sent twice or lost");
    let usage = usage(&events).unwrap();
    assert_eq!((usage.input, usage.cache_read, usage.cache_write, usage.reasoning), (416, 2048, 1536, 96));
    assert_eq!(events.last(), Some(&Event::Stop(StopReason::ToolUse)));
}

#[test]
fn a_malformed_echo_still_fails_after_arguments_have_streamed() {
    for arguments in [r#"{"path":"src"}"#, r#""\uDC00""#] {
        let done = format!(r#"{{"type":"response.output_item.done","output_index":0,"item":{{"type":"function_call","arguments":{arguments}}}}}"#);
        let stream = [
            r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","call_id":"call_a","name":"list"}}"#,
            r#"{"type":"response.function_call_arguments.delta","output_index":0,"delta":"{}"}"#,
            done.as_str(),
        ]
        .map(frame)
        .concat();
        let (events, error) = support::decode(&stream);
        assert_eq!(error, Some(MALFORMED), "{arguments}");
        assert_eq!(events.last(), Some(&Event::ToolArguments { index: 0, delta: "{}".into() }), "{events:?}");
    }
}

#[test]
fn a_function_call_without_deltas_takes_its_arguments_from_the_done_item() {
    let stream = [
        r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","call_id":"call_a","name":"list","arguments":""}}"#,
        r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","call_id":"call_a","name":"list","arguments":"{\"dir\":\"src\"}"}}"#,
        r#"{"type":"response.completed","response":{"usage":null}}"#,
    ]
    .map(frame)
    .concat();
    let (events, error) = support::decode(&stream);
    assert_eq!(error, None);
    assert!(events.contains(&Event::ToolArguments { index: 0, delta: r#"{"dir":"src"}"#.into() }), "{events:?}");
}

#[test]
fn a_function_call_without_deltas_takes_empty_object_arguments_from_the_done_item() {
    let stream = [
        r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","call_id":"call_a","name":"list","arguments":""}}"#,
        r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","call_id":"call_a","name":"list","arguments":"{}"}}"#,
        r#"{"type":"response.completed","response":{"usage":null}}"#,
    ]
    .map(frame)
    .concat();
    let (events, error) = support::decode(&stream);
    assert_eq!(error, None);
    let arguments = events.iter().position(|e| e == &Event::ToolArguments { index: 0, delta: "{}".into() });
    let end = events.iter().position(|e| e == &Event::ToolCallEnd { index: 0 });
    assert!(arguments < end && arguments.is_some(), "{events:?}");
}

#[test]
fn a_function_call_with_an_empty_delta_takes_its_arguments_from_the_done_item() {
    let stream = [
        r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","call_id":"call_a","name":"list","arguments":""}}"#,
        r#"{"type":"response.function_call_arguments.delta","output_index":0,"delta":""}"#,
        r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","call_id":"call_a","name":"list","arguments":"{\"a\":1}"}}"#,
    ]
    .map(frame)
    .concat();
    let (events, error) = support::decode(&stream);
    assert_eq!(error, None);
    let arguments = events.iter().position(|e| e == &Event::ToolArguments { index: 0, delta: r#"{"a":1}"#.into() });
    let end = events.iter().position(|e| e == &Event::ToolCallEnd { index: 0 });
    assert!(arguments < end && arguments.is_some(), "{events:?}");
}

// JSON white space is the space, tab, line feed and carriage return only (RFC 8259, section 2).
#[test]
fn arguments_of_other_white_space_in_the_done_item_are_passed_on() {
    for (escape, sent) in [("\\u00a0", "\u{a0}"), ("\\u000b", "\u{b}"), ("\\u00a0{}", "\u{a0}{}")] {
        let stream = [
            r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","call_id":"call_a","name":"list","arguments":""}}"#,
            &format!(
                r#"{{"type":"response.output_item.done","output_index":0,"item":{{"type":"function_call","call_id":"call_a","name":"list","arguments":"{escape}"}}}}"#
            ),
        ]
        .map(frame)
        .concat();
        let (events, error) = support::decode(&stream);
        assert_eq!(error, None);
        assert!(events.contains(&Event::ToolArguments { index: 0, delta: sent.into() }), "{escape}: {events:?}");
    }
}

#[test]
fn a_refusal_is_shown_and_stops_as_refused() {
    let (events, error) = support::decode(REFUSAL);
    assert_eq!(error, None);
    assert_eq!(text(&events), "I can't help with that request.");
    assert_eq!(events.last(), Some(&Event::Stop(StopReason::Refused)));
}

#[test]
fn an_incomplete_reply_stops_at_the_output_limit() {
    let (events, error) = support::decode(INCOMPLETE);
    assert_eq!(error, None);
    assert_eq!(usage(&events).map(|u| u.reasoning), Some(250));
    assert_eq!(events.last(), Some(&Event::Stop(StopReason::MaxOutput)));
}

#[test]
fn an_incomplete_reply_stopped_by_the_content_filter_is_refused() {
    let filtered = INCOMPLETE.replace(r#""reason":"max_output_tokens""#, r#""reason":"content_filter""#);
    let (events, error) = support::decode(&filtered);
    assert_eq!(error, None);
    assert_eq!(events.last(), Some(&Event::Stop(StopReason::Refused)));
}

#[test]
fn a_plan_usage_limit_in_the_stream_is_a_lasting_limit() {
    let (events, error) = support::decode(FAILED);
    assert!(events.is_empty());
    let Some(CallError::Limited(limit)) = error else { panic!("not a limit: {error:?}") };
    assert_eq!(limit.kind(), LimitKind::Lasting);
}

#[test]
fn an_error_event_after_text_is_a_provider_fault() {
    let (events, error) = support::decode(ERROR);
    assert_eq!(text(&events), "Partial");
    assert_eq!(error, Some(CallError::Transport(Fault::Provider)));
}

#[test]
fn streamed_failures_map_to_what_the_caller_does_next() {
    let failed = |code: &str| {
        let stream = frame(&format!(r#"{{"type":"response.failed","response":{{"error":{{"code":"{code}","message":"m"}}}}}}"#));
        support::decode(&stream).1
    };
    assert!(matches!(failed("insufficient_quota"), Some(CallError::Limited(l)) if l.kind() == LimitKind::Lasting));
    assert!(matches!(failed("slow_down"), Some(CallError::Limited(l)) if l.kind() == LimitKind::Unattributed));
    assert_eq!(failed("subscription_sharing_invalid_user"), Some(CallError::Unauthorized));
    assert!(matches!(failed("subscription_sharing_unsupported_capability"), Some(CallError::Invalid { .. })));
    assert_eq!(failed("server_error"), Some(CallError::Transport(Fault::Provider)));
    assert_eq!(failed("vector_store_timeout"), Some(CallError::Transport(Fault::Provider)));
    assert!(matches!(failed("rate_limit_exceeded"), Some(CallError::Limited(l)) if l.kind() == LimitKind::Unattributed));
    for code in ["invalid_prompt", "image_too_large", "image_file_not_found"] {
        assert!(matches!(failed(code), Some(CallError::Invalid { .. })), "a request that cannot be served is retried: {code}");
    }
    let gone = frame(r#"{"type":"response.failed","response":{"error":{"code":"image_file_not_found","message":"file-Img9 was not found"}}}"#);
    assert_eq!(support::decode(&gone).1, Some(CallError::FileGone { file: "file-Img9".into() }));
    let named = support::decode(&frame(r#"{"type":"error","code":"unknown_parameter","message":"m","param":"top_p"}"#)).1;
    assert!(matches!(named, Some(CallError::Invalid { .. })), "an error that names a parameter is retried: {named:?}");
    let uncoded = support::decode(&frame(r#"{"type":"error","code":null,"message":"m","param":"top_p"}"#)).1;
    assert_eq!(uncoded, Some(CallError::Invalid { status: None, message: "error: m".into() }), "an uncoded error that names a parameter");
}

#[test]
fn unknown_events_and_items_are_skipped() {
    let (events, error) = support::decode(UNKNOWN);
    assert_eq!(error, None);
    assert_eq!(text(&events), "Done.");
    assert_eq!(events.last(), Some(&Event::Stop(StopReason::EndTurn)));
}

#[test]
fn an_unknown_item_is_skipped_whatever_its_other_fields_hold() {
    // A `tool_search_call` item carries its `arguments` as an object, and `name`, `role` and
    // `phase` hold values that are not strings, unlike the fields of a function call or message.
    let item = r#"{"id":"ts_1","type":"tool_search_call","status":"completed","arguments":{"query":"files"},"name":7,"role":["x"],"phase":{}}"#;
    let escaped = item.replace("tool_search_call", r"tool\u005fsearch_call");
    let stream = [
        frame(&format!(r#"{{"type":"response.output_item.added","output_index":0,"item":{item}}}"#)),
        frame(&format!(r#"{{"type":"response.output_item.done","output_index":0,"item":{escaped}}}"#)),
        frame(r#"{"type":"response.completed","response":{"usage":{"input_tokens":3,"output_tokens":1}}}"#),
    ]
    .concat();
    let (events, error) = support::decode(&stream);
    assert_eq!(error, None);
    assert_eq!(events.last(), Some(&Event::Stop(StopReason::EndTurn)));
}

#[test]
fn events_that_break_the_item_rules_fail() {
    let added = |index: u32, kind: &str| {
        frame(&format!(r#"{{"type":"response.output_item.added","output_index":{index},"item":{{"type":"{kind}","call_id":"c","name":"n"}}}}"#))
    };
    let text_delta = |index: u32| frame(&format!(r#"{{"type":"response.output_text.delta","output_index":{index},"delta":"x"}}"#));
    let args_delta = |index: u32| frame(&format!(r#"{{"type":"response.function_call_arguments.delta","output_index":{index},"delta":"x"}}"#));
    let done =
        |index: u32, kind: &str| frame(&format!(r#"{{"type":"response.output_item.done","output_index":{index},"item":{{"type":"{kind}"}}}}"#));
    let completed = frame(r#"{"type":"response.completed","response":{}}"#);
    let cases = [
        ("a delta for an item that is not open", text_delta(0)),
        ("a done for an item that is not open", done(0, "message")),
        ("a second added for an open item", [added(0, "message"), added(0, "message")].concat()),
        ("text for a function call", [added(0, "function_call"), text_delta(0)].concat()),
        ("arguments for a message", [added(0, "message"), args_delta(0)].concat()),
        ("a done of another type", [added(0, "message"), done(0, "reasoning")].concat()),
        ("a done of a different unknown type", [added(0, "tool_search_call"), done(0, "web_search_call"), completed.clone()].concat()),
        ("a function call without its id", frame(r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call"}}"#)),
        ("a completed reply with an item open", [added(0, "message"), completed].concat()),
        ("an event that is not JSON", frame("not json")),
        (
            "an added message whose role is not a string",
            [
                frame(r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"message","role":7}}"#),
                done(0, "message"),
                frame(r#"{"type":"response.completed","response":{}}"#),
            ]
            .concat(),
        ),
        (
            "a done function call whose name is not a string",
            [
                added(0, "function_call"),
                frame(r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","call_id":"c","name":7}}"#),
                frame(r#"{"type":"response.completed","response":{}}"#),
            ]
            .concat(),
        ),
        (
            "a done function call for an unknown added item",
            [
                frame(r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"tool_search_call","arguments":{}}}"#),
                frame(r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","call_id":"c","name":"n"}}"#),
                frame(r#"{"type":"response.completed","response":{}}"#),
            ]
            .concat(),
        ),
        (
            "an added item that is not an object",
            [
                frame(r#"{"type":"response.output_item.added","output_index":0,"item":["message"]}"#),
                done(0, "message"),
                frame(r#"{"type":"response.completed","response":{}}"#),
            ]
            .concat(),
        ),
    ];
    for (what, stream) in cases {
        assert_eq!(support::decode(&stream).1, Some(MALFORMED), "{what}");
    }
}

#[test]
fn more_than_the_most_open_items_fails() {
    let added = |index: usize| frame(&format!(r#"{{"type":"response.output_item.added","output_index":{index},"item":{{"type":"message"}}}}"#));
    let most: String = (0..MAX_OPEN_ITEMS).map(added).collect();
    assert_eq!(support::decode(&most), (Vec::new(), None));
    let more = most + &added(MAX_OPEN_ITEMS);
    assert_eq!(support::decode(&more).1, Some(MALFORMED));
}

#[test]
fn a_reasoning_item_over_the_limit_fails() {
    let item = |len: usize| {
        let filler = "x".repeat(len);
        let added = frame(r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"reasoning"}}"#);
        let done = frame(&format!(
            r#"{{"type":"response.output_item.done","output_index":0,"item":{{"type":"reasoning","encrypted_content":"{filler}"}}}}"#
        ));
        [added, done].concat()
    };
    // The item's JSON text around the filler.
    let overhead = r#"{"type":"reasoning","encrypted_content":""}"#.len();
    let decode = |stream: &str| {
        let mut sse = craft_chat::SseDecoder::new(64 << 20);
        let mut events = Vec::new();
        let mut out = Vec::new();
        sse.feed(stream.as_bytes(), &mut events).unwrap();
        let mut decoder = craft_chat::WireFormat::decoder(&support::wire());
        events.iter().try_for_each(|e| decoder.decode(e, &mut out)).map(|()| out)
    };
    assert!(matches!(decode(&item(MAX_KEPT - overhead)).as_deref(), Ok([Event::Opaque(_)])));
    assert_eq!(decode(&item(MAX_KEPT - overhead + 1)).err(), Some(MALFORMED));
}
