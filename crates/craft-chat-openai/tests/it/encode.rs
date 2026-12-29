//! The encoded request body against the Responses API reference.

use craft_chat::{
    CacheHint, CallError, Effort, FileKind, FileRef, FileSource, Opaque, Part, Request, SystemBlock, Thinking, ToolDef, WireFormat as _,
};
use craft_chat_openai::encode::MAX_TOOL_OUTPUT;
use craft_chat_openai::{RESPONSES_PATH, TOOL_NAMESPACE};
use serde_json::{Value, json};

use crate::support::{self, PROVIDER, assistant, body, body_with, request, user};

fn encode_err(request: &Request) -> CallError {
    support::wire().encode(request, &mut Vec::new()).unwrap_err()
}

fn tool(name: &str, schema: &str) -> ToolDef {
    ToolDef { name: name.into(), description: "reads a file".into(), schema: schema.into() }
}

fn call(id: &str, arguments: &str) -> Part {
    Part::ToolCall { id: id.into(), name: "read_file".into(), arguments: arguments.into() }
}

fn result(call_id: &str, content: &str) -> Part {
    Part::ToolResult { call_id: call_id.into(), content: content.into(), is_error: false }
}

#[test]
fn every_call_is_streamed_and_not_stored() {
    let mut head_body = Vec::new();
    let head = support::wire().encode(&request(vec![user(vec![Part::Text("hi".into())])]), &mut head_body).unwrap();
    assert_eq!(head.path, RESPONSES_PATH);
    let body: Value = serde_json::from_slice(&head_body).unwrap();
    assert_eq!((&body["store"], &body["stream"]), (&json!(false), &json!(true)));
    assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(body["prompt_cache_key"], "conversation-1");
    assert_eq!(body["input"], json!([{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}]));
}

#[test]
fn the_system_prompt_is_a_developer_message_with_its_breakpoints() {
    let mut request = request(vec![user(vec![Part::Text("q".into())])]);
    request.system = vec![
        SystemBlock { text: "rules".into(), cache: CacheHint::None },
        SystemBlock { text: "project".into(), cache: CacheHint::Breakpoint },
        SystemBlock { text: "today".into(), cache: CacheHint::None },
    ];
    let body = body(&request);
    let developer = &body["input"][0];
    assert_eq!(developer["role"], "developer", "a plan sign-in rejects system messages");
    let parts: Vec<(&str, bool)> =
        developer["content"].as_array().unwrap().iter().map(|p| (p["text"].as_str().unwrap(), p.get("prompt_cache_breakpoint").is_some())).collect();
    assert_eq!(parts, [("rules", false), ("project", true), ("today", false)]);
}

#[test]
fn a_breakpoint_on_an_empty_system_block_moves_to_the_block_before() {
    let mut request = request(Vec::new());
    request.system = vec![
        SystemBlock { text: String::new(), cache: CacheHint::Breakpoint },
        SystemBlock { text: "rules".into(), cache: CacheHint::None },
        SystemBlock { text: String::new(), cache: CacheHint::Breakpoint },
    ];
    let body = body(&request);
    assert_eq!(
        body["input"],
        json!([{"type":"message","role":"developer","content":[
            {"type":"input_text","text":"rules","prompt_cache_breakpoint":{"mode":"explicit"}}
        ]}])
    );
}

#[test]
fn parts_keep_their_order_across_messages_and_items() {
    let request = request(vec![
        user(vec![Part::Text("read it".into())]),
        assistant(vec![Part::Text("Reading.".into()), call("c1", r#" {"path": "a"} "#), Part::Text(String::new())]),
        user(vec![result("c1", "contents"), Part::Text("now b".into())]),
    ]);
    let body = body(&request);
    let kinds: Vec<(String, String)> = body["input"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| (item["type"].as_str().unwrap().to_owned(), item["role"].as_str().unwrap_or("").to_owned()))
        .collect();
    let expected = [("message", "user"), ("message", "assistant"), ("function_call", ""), ("function_call_output", ""), ("message", "user")];
    assert_eq!(kinds, expected.map(|(a, b)| (a.to_owned(), b.to_owned())));
    assert_eq!(body["input"][1]["content"], "Reading.");
    assert_eq!(
        body["input"][2],
        json!({"type":"function_call","call_id":"c1","name":"read_file","namespace":TOOL_NAMESPACE,"arguments":r#"{"path": "a"}"#})
    );
    assert_eq!(body["input"][3], json!({"type":"function_call_output","call_id":"c1","output":"contents"}));
}

#[test]
fn empty_arguments_are_an_empty_object_and_bad_ones_fail_before_sending() {
    let body = body(&request(vec![assistant(vec![call("c1", "  ")])]));
    assert_eq!(body["input"][0]["arguments"], "{}");
    for bad in ["[1]", "{", "\"text\"", "{} {}", "\u{a0}", "\u{b}"] {
        assert!(matches!(encode_err(&request(vec![assistant(vec![call("c1", bad)])])), CallError::Invalid { status: None, .. }), "{bad:?}");
    }
}

#[test]
fn tools_are_grouped_in_one_namespace_unless_the_route_takes_them_at_the_top() {
    let mut request = request(Vec::new());
    request.tools = vec![tool("read_file", r#"{"type":"object"}"#), tool("list-dir", r#"{"type":"object","properties":{}}"#)];
    let body = body(&request);
    assert_eq!(body["tools"].as_array().unwrap().len(), 1);
    assert_eq!(body["tools"][0]["type"], "namespace");
    assert_eq!(
        body["tools"][0]["tools"][1],
        json!({"type":"function","name":"list-dir","description":"reads a file","parameters":{"type":"object","properties":{}},"strict":false})
    );

    let top = body_with(&support::wire().without_tool_namespace(), &request);
    assert_eq!(top["tools"].as_array().map(Vec::len), Some(2));
    assert_eq!(top["tools"][0]["type"], "function");
    let calls = body_with(&support::wire().without_tool_namespace(), &support::request(vec![assistant(vec![call("c", "{}")])]));
    assert!(calls["input"][0].get("namespace").is_none(), "a call names a namespace the tools are not in");
}

#[test]
fn every_tool_is_sent_non_strict_so_its_optional_parameters_stay_optional() {
    let schema = r#"{"type":"object","properties":{"path":{"type":"string"},"limit":{"type":"integer"}},"required":["path"]}"#;
    let mut request = request(Vec::new());
    request.tools = vec![tool("read_file", schema), tool("list-dir", r#"{"type":"object"}"#)];
    let grouped = body(&request);
    let top = body_with(&support::wire().without_tool_namespace(), &request);
    for function in grouped["tools"][0]["tools"].as_array().unwrap().iter().chain(top["tools"].as_array().unwrap()) {
        assert_eq!(function["strict"], json!(false), "{function}");
    }
    assert_eq!(top["tools"][0]["parameters"], serde_json::from_str::<Value>(schema).unwrap(), "the schema is sent as the caller wrote it");
}

#[test]
fn every_tool_is_sent_strict_when_the_wire_opts_in() {
    let schema = r#"{"type":"object","properties":{},"required":[],"additionalProperties":false}"#;
    let mut request = request(Vec::new());
    request.tools = vec![tool("read_file", schema), tool("list-dir", schema)];
    let wire = support::wire();
    assert!(!wire.strict_tools());
    let wire = wire.with_strict_tools();
    assert!(wire.strict_tools());

    let grouped = body_with(&wire, &request);
    let top = body_with(&wire.without_tool_namespace(), &request);
    assert_eq!(grouped["tools"][0]["type"], "namespace");
    for functions in [&grouped["tools"][0]["tools"], &top["tools"]] {
        let functions = functions.as_array().unwrap();
        assert_eq!(functions.len(), request.tools.len());
        for function in functions {
            assert_eq!(function["type"], "function");
            assert_eq!(function["strict"], json!(true), "{function}");
        }
    }
}

#[test]
fn a_tool_with_a_bad_name_or_schema_fails_before_sending() {
    for (name, schema) in [("read file", "{}"), ("", "{}"), (&*"n".repeat(129), "{}"), ("read", "[]"), ("read", "nope")] {
        let mut request = request(Vec::new());
        request.tools = vec![tool(name, schema)];
        assert!(matches!(encode_err(&request), CallError::Invalid { .. }), "{name:?} {schema:?}");
    }
    let mut request = request(Vec::new());
    request.tools = vec![tool("ok", "{}")];
    let bad_namespace = support::wire().with_tool_namespace("my tools", "d");
    assert!(bad_namespace.encode(&request, &mut Vec::new()).is_err());
}

#[test]
fn reasoning_goes_back_byte_for_byte_only_to_its_own_provider() {
    let item = r#"{"id":"rs_1","type":"reasoning","summary":[],"encrypted_content":"AAAA"}"#;
    let own = Opaque::new(PROVIDER, "account-1", item.as_bytes().to_vec());
    let other = Opaque::new("another", "account-1", item.as_bytes().to_vec());
    let request = request(vec![assistant(vec![Part::Opaque(other), Part::Opaque(own), Part::Text("answer".into())])]);
    let mut raw = Vec::new();
    support::wire().encode(&request, &mut raw).unwrap();
    let raw = String::from_utf8(raw).unwrap();
    assert_eq!(raw.matches(item).count(), 1, "the reasoning item is changed, lost or sent for another provider");

    for bad in [
        r#"{"type":"message"}"#,
        r#"{"type":"message","role":"user"}"#,
        r#"{"type":"function_call"}"#,
        r#"["message","assistant"]"#,
        r#"{"type":"message","role":"assistant"} null"#,
        "\u{a0}{\"type\":\"message\",\"role\":\"assistant\"}",
    ] {
        let not_kept = Opaque::new(PROVIDER, "a", bad.as_bytes().to_vec());
        assert!(matches!(encode_err(&support::request(vec![assistant(vec![Part::Opaque(not_kept)])])), CallError::Invalid { .. }), "{bad}");
    }
}

#[test]
fn a_kept_message_goes_back_with_its_phase_in_place_of_its_text() {
    let item = r#"{"id":"msg_1","type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"Reading.","annotations":[]}]}"#;
    let kept = |provider: &str| Part::Opaque(Opaque::new(provider, "a", item.as_bytes().to_vec()));
    let request = request(vec![assistant(vec![
        Part::Text("Read".into()),
        Part::Text("ing.".into()),
        kept(PROVIDER),
        call("c1", "{}"),
        Part::Text("Done.".into()),
    ])]);
    let body = body(&request);
    let input = body["input"].as_array().unwrap();
    assert_eq!(input.len(), 3, "{input:?}");
    assert_eq!(input[0]["phase"], "commentary", "the text is sent instead of its item, or twice");
    assert_eq!(input[1]["type"], "function_call");
    assert_eq!(input[2], json!({"type":"message","role":"assistant","content":"Done."}));

    let other = body_with(&support::wire(), &support::request(vec![assistant(vec![Part::Text("Reading.".into()), kept("another")])]));
    assert_eq!(other["input"], json!([{"type":"message","role":"assistant","content":"Reading."}]), "another provider's item drops the text");
}

#[test]
fn a_kept_message_replaces_only_its_own_text() {
    let item = r#"{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"Second."}]}"#;
    let kept = Part::Opaque(Opaque::new(PROVIDER, "a", item.as_bytes().to_vec()));
    let input = |parts: Vec<Part>| body(&request(vec![assistant(parts)]))["input"].clone();

    // An earlier message without a phase, streamed into the same run of text.
    let both = input(vec![Part::Text("First. ".into()), Part::Text("Sec".into()), Part::Text("ond.".into()), kept.clone()]);
    assert_eq!(both[0], json!({"type":"message","role":"assistant","content":"First. "}), "the earlier message is lost");
    assert_eq!(both[1]["phase"], "final_answer");
    assert_eq!(both.as_array().map(Vec::len), Some(2));

    // Text changed after the reply is sent as it is, and the item is left out.
    let edited = input(vec![Part::Text("Edited.".into()), kept.clone()]);
    assert_eq!(edited, json!([{"type":"message","role":"assistant","content":"Edited."}]));

    // An item kept without its text is sent alone.
    let alone = input(vec![kept]);
    assert_eq!(alone.as_array().map(Vec::len), Some(1));
    assert_eq!(alone[0]["phase"], "final_answer");
}

#[test]
fn files_are_sent_inline_as_data_urls_or_by_id() {
    let inline = |kind, media: &str| Part::File(FileRef { kind, media_type: media.into(), source: FileSource::Inline(vec![0xff, 0x00, 0x7f]) });
    let uploaded = |kind| Part::File(FileRef { kind, media_type: "application/pdf".into(), source: FileSource::Uploaded("file-Abc1".into()) });
    let body = body(&request(vec![user(vec![
        inline(FileKind::Image, "image/png"),
        inline(FileKind::Document, "application/pdf"),
        uploaded(FileKind::Image),
        uploaded(FileKind::Document),
    ])]));
    let content = &body["input"][0]["content"];
    assert_eq!(content[0], json!({"type":"input_image","image_url":"data:image/png;base64,/wB/"}));
    assert_eq!(content[1], json!({"type":"input_file","filename":"document.pdf","file_data":"data:application/pdf;base64,/wB/"}));
    assert_eq!(content[2], json!({"type":"input_image","file_id":"file-Abc1"}));
    assert_eq!(content[3], json!({"type":"input_file","file_id":"file-Abc1"}));

    for (media, name) in [
        ("application/vnd.openxmlformats-officedocument.wordprocessingml.document", "document.docx"),
        ("Text/Plain", "document.txt"),
        ("application/x-unknown", "document"),
    ] {
        let body = support::body(&request(vec![user(vec![inline(FileKind::Document, media)])]));
        assert_eq!(body["input"][0]["content"][0]["filename"], name, "{media}");
    }

    for media in ["image", "image/", "image/png\"", "image/png;x=1", "a/b/c"] {
        let request = request(vec![user(vec![inline(FileKind::Image, media)])]);
        assert!(matches!(encode_err(&request), CallError::Invalid { .. }), "{media}");
    }
    let in_assistant = request(vec![assistant(vec![inline(FileKind::Image, "image/png")])]);
    assert!(matches!(encode_err(&in_assistant), CallError::Invalid { .. }));
}

#[test]
fn a_message_breakpoint_goes_on_its_last_part_that_can_carry_one() {
    let mut text_last = user(vec![Part::Text("a".into()), Part::Text("b".into()), call("c", "{}")]);
    text_last.cache = CacheHint::Breakpoint;
    let body = body(&request(vec![text_last]));
    let marks: Vec<bool> = body["input"][0]["content"].as_array().unwrap().iter().map(|p| p.get("prompt_cache_breakpoint").is_some()).collect();
    assert_eq!(marks, [false, true]);

    let mut result_last = user(vec![Part::Text("a".into()), result("c", "out")]);
    result_last.cache = CacheHint::Breakpoint;
    let body = support::body(&request(vec![result_last.clone()]));
    assert_eq!(body["input"][1]["output"], json!([{"type":"input_text","text":"out","prompt_cache_breakpoint":{"mode":"explicit"}}]));
    assert!(body["input"][0]["content"][0].get("prompt_cache_breakpoint").is_none());

    let off = body_with(&support::wire().without_cache_breakpoints(), &request(vec![result_last]));
    assert_eq!(off["input"][1]["output"], "out", "a breakpoint is sent when they are off");
}

#[test]
fn effort_and_the_output_limit_are_sent_as_the_route_allows() {
    let mut request = request(Vec::new());
    request.options.effort = Some(Effort::High);
    request.options.max_output = Some(4096);
    let body = body(&request);
    assert_eq!(body["reasoning"], json!({"effort":"high"}));
    assert!(body.get("max_output_tokens").is_none(), "a plan sign-in refuses max_output_tokens");
    let limited = body_with(&support::wire().with_output_limit(), &request);
    assert_eq!(limited["max_output_tokens"], 4096);
}

/// The model pages that list `none` among the supported efforts, by model id, dated snapshot and
/// the `gpt-5.6` alias of GPT-5.6 Sol.
#[test]
fn thinking_off_sends_effort_none_in_place_of_the_effort() {
    let mut request = request(vec![user(vec![Part::Text("hi".into())])]);
    request.options.thinking = Thinking::Off;
    for effort in [None, Some(Effort::Low), Some(Effort::Medium), Some(Effort::High)] {
        request.options.effort = effort;
        for model in [
            "gpt-6.1-terra",
            "gpt-6-sol",
            "gpt-6-luna",
            "gpt-5.6",
            "gpt-5.6-sol",
            "gpt-5.6-terra",
            "gpt-5.6-luna",
            "gpt-5.5",
            "gpt-5.5-2026-04-23",
            "gpt-5.4",
            "gpt-5.4-2026-03-05",
            "gpt-5.4-mini",
            "gpt-5.4-mini-2026-03-17",
            "gpt-5.4-nano",
            "gpt-5.4-nano-2026-03-17",
            "gpt-5.2",
            "gpt-5.2-2025-12-11",
            "gpt-5.1",
            "gpt-5.1-2025-11-13",
        ] {
            request.model = model.into();
            assert_eq!(body(&request)["reasoning"], json!({"effort":"none"}), "{model} with {effort:?} is not sent none");
        }
    }
    request.options.thinking = Thinking::Default;
    request.options.effort = None;
    assert!(body(&request).get("reasoning").is_none(), "the default sends a reasoning field");
}

/// GPT-6.2 Astra and Sol reject `none`, GPT-6.1 Sol and GPT-6 Astra do not support it, GPT-5.5 Pro,
/// GPT-5.4 Pro and GPT-5.2 Pro start at `medium`, GPT-5 pro supports only `high`, GPT-5.3-Codex
/// starts at `low` and GPT-5 starts at `minimal`.
#[test]
fn thinking_off_fails_before_sending_for_a_model_that_cannot_turn_it_off() {
    let mut request = request(vec![user(vec![Part::Text("hi".into())])]);
    request.options.thinking = Thinking::Off;
    for model in [
        "gpt-6.2-astra",
        "gpt-6.2-sol",
        "gpt-6.1-sol",
        "gpt-6-astra",
        "gpt-5.5-pro",
        "gpt-5.4-pro",
        "gpt-5.2-pro",
        "gpt-5-pro",
        "gpt-5.3-codex",
        "gpt-5",
        "model-a",
    ] {
        request.model = model.into();
        let mut body = Vec::new();
        let error = support::wire().encode(&request, &mut body).unwrap_err();
        assert!(matches!(&error, CallError::Invalid { status: None, message } if message.contains(model)), "{model}: {error:?}");
        assert!(body.is_empty(), "{model}: the conversation is written before the call fails");
    }
}

#[test]
fn the_callers_thinking_off_models_replace_the_default() {
    let mut request = request(vec![user(vec![Part::Text("hi".into())])]);
    request.options.thinking = Thinking::Off;
    let wire = support::wire().with_thinking_off_models(["my-luna-deployment"]);
    assert_eq!(wire.thinking_off_models(), ["my-luna-deployment"]);
    request.model = "my-luna-deployment".into();
    assert_eq!(body_with(&wire, &request)["reasoning"], json!({"effort":"none"}));
    request.model = "gpt-6-luna".into();
    assert!(wire.encode(&request, &mut Vec::new()).is_err(), "a model left off the caller's list is still turned off");
    let none = support::wire().with_thinking_off_models(Vec::<String>::new());
    assert!(none.encode(&request, &mut Vec::new()).is_err(), "an empty list still turns reasoning off");
}

#[test]
fn a_tool_result_longer_than_the_api_accepts_fails_before_sending() {
    // Multi-byte characters: more bytes than the limit, but not more characters.
    let fits = "é".repeat(MAX_TOOL_OUTPUT);
    assert!(support::wire().encode(&request(vec![user(vec![result("c", &fits)])]), &mut Vec::new()).is_ok());
    let over = "x".repeat(MAX_TOOL_OUTPUT + 1);
    assert!(matches!(encode_err(&request(vec![user(vec![result("c", &over)])])), CallError::Invalid { .. }));
}
