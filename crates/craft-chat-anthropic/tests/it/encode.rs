//! Requests encode as the Messages API reference describes.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use craft_chat::{
    CacheHint, CallError, Effort, FileKind, FileRef, FileSource, Head, Message, Opaque, Part, Role, SystemBlock, Thinking, Token, ToolDef,
    WireFormat as _,
};
use craft_chat_anthropic::{API_VERSION, DEFAULT_MAX_OUTPUT, MESSAGES_PATH, ThinkingOff};

use crate::support::{self, PROVIDER, request, user};

fn header<'a>(head: &'a Head, name: &str) -> Option<&'a str> {
    head.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn encode_err(request: &craft_chat::Request) -> CallError {
    support::wire().encode(request, &mut Vec::new()).unwrap_err()
}

#[test]
fn a_request_is_a_streamed_call_with_the_version_and_no_credential() {
    let request = request(vec![user(vec![Part::Text("hello \"there\"\n".into())])]);
    let mut body = Vec::new();
    let mut head = support::wire().encode(&request, &mut body).unwrap();
    assert_eq!(head.path, MESSAGES_PATH);
    assert_eq!(header(&head, "anthropic-version"), Some(API_VERSION));
    assert_eq!(header(&head, "authorization"), None, "the encoded request carries a credential");
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["stream"], true);
    assert_eq!(json["model"], "model-a");
    assert_eq!(json["max_tokens"], DEFAULT_MAX_OUTPUT, "a request without an output limit has no max_tokens");
    assert_eq!(json["messages"][0]["content"][0]["text"], "hello \"there\"\n");
    support::wire().authorize(&Token::new("secret-1"), &mut head);
    assert_eq!(header(&head, "authorization"), Some("Bearer secret-1"));
    assert_eq!(header(&head, "anthropic-workspace-id"), None, "a workspace is sent when none was set");
}

#[test]
fn a_set_workspace_goes_with_the_credential() {
    let wire = support::wire().with_workspace("wrkspc_01AbCdEfGhJkLmNpQrStUvWx");
    assert_eq!(wire.workspace(), Some("wrkspc_01AbCdEfGhJkLmNpQrStUvWx"));
    let request = request(vec![user(vec![Part::Text("hello".into())])]);
    let mut head = wire.encode(&request, &mut Vec::new()).unwrap();
    assert_eq!(header(&head, "anthropic-workspace-id"), None, "the workspace is sent by encode instead of with the credential");
    wire.authorize(&Token::new("secret-1"), &mut head);
    assert_eq!(header(&head, "authorization"), Some("Bearer secret-1"));
    assert_eq!(header(&head, "anthropic-workspace-id"), Some("wrkspc_01AbCdEfGhJkLmNpQrStUvWx"));
    assert_eq!(support::wire().workspace(), None);
}

#[test]
fn the_output_limit_and_effort_are_sent_when_set() {
    let mut request = request(vec![user(vec![Part::Text("hi".into())])]);
    request.options.max_output = Some(512);
    request.options.effort = Some(Effort::High);
    let json = support::body(&request);
    assert_eq!(json["max_tokens"], 512);
    assert_eq!(json["output_config"]["effort"], "high");
    request.options.effort = None;
    assert!(support::body(&request).get("output_config").is_none());
}

/// The thinking page's table: thinking is off on these models until `adaptive` is sent, later
/// models think without the field, and earlier ones refuse `adaptive` with a 400 error.
#[test]
fn adaptive_thinking_is_sent_only_to_the_models_that_need_it_to_think() {
    let mut request = request(vec![user(vec![Part::Text("hi".into())])]);
    request.options.effort = Some(Effort::Medium);
    for model in ["claude-opus-4-8", "claude-opus-4-7", "claude-opus-4-6", "claude-sonnet-4-6"] {
        request.model = model.into();
        let json = support::body(&request);
        assert_eq!(json["thinking"], serde_json::json!({"type": "adaptive"}), "{model} is sent no adaptive thinking");
        assert_eq!(json["output_config"]["effort"], "medium", "{model} loses its effort");
    }
    for model in ["claude-opus-5-5", "claude-sonnet-5", "claude-opus-4-5-20251101", "claude-haiku-4-5-20251001", "claude-sonnet-4-6-x", "model-a"] {
        request.model = model.into();
        assert!(support::body(&request).get("thinking").is_none(), "{model} is sent a thinking field");
    }
}

#[test]
fn the_callers_adaptive_thinking_models_replace_the_default() {
    let mut request = request(vec![user(vec![Part::Text("hi".into())])]);
    let body = |wire: &craft_chat_anthropic::AnthropicWire, request: &craft_chat::Request| -> serde_json::Value {
        let mut body = Vec::new();
        wire.encode(request, &mut body).unwrap();
        serde_json::from_slice(&body).unwrap()
    };
    let deployments = support::wire().with_adaptive_thinking_models(["my-opus-deployment"]);
    request.model = "my-opus-deployment".into();
    assert_eq!(body(&deployments, &request)["thinking"]["type"], "adaptive");
    request.model = "claude-sonnet-4-6".into();
    assert!(body(&deployments, &request).get("thinking").is_none(), "a model left off the caller's list is still sent thinking");
    let none = support::wire().with_adaptive_thinking_models(Vec::<String>::new());
    assert!(body(&none, &request).get("thinking").is_none(), "an empty list still sends thinking");
}

/// The thinking page's table: the models that are off without a `thinking` field get none, by
/// their dated ids and by the aliases that resolve to them,
/// Sonnet 5.5 refuses `disabled` and takes `between_tools` with no other field, and the others
/// that think by default take `disabled`.
#[test]
fn thinking_off_sends_what_each_model_accepts() {
    let mut request = request(vec![user(vec![Part::Text("hi".into())])]);
    request.options.thinking = Thinking::Off;
    request.options.effort = Some(Effort::High);
    for model in ["claude-opus-4-8", "claude-opus-4-7", "claude-opus-4-6", "claude-sonnet-4-6", "claude-opus-4-5-20251101", "claude-opus-4-5"] {
        request.model = model.into();
        let json = support::body(&request);
        assert!(json.get("thinking").is_none(), "{model} is sent a thinking field with thinking off");
        assert_eq!(json["output_config"]["effort"], "high", "{model} loses its effort");
    }
    // Haiku 4.5 takes no effort.
    request.options.effort = None;
    for model in ["claude-haiku-4-5-20251001", "claude-haiku-4-5"] {
        request.model = model.into();
        assert!(support::body(&request).get("thinking").is_none(), "{model} is sent a thinking field with thinking off");
    }
    request.options.effort = Some(Effort::High);
    for model in ["claude-haiku-5-5", "claude-opus-5", "claude-sonnet-5"] {
        request.model = model.into();
        assert_eq!(support::body(&request)["thinking"], serde_json::json!({"type": "disabled"}), "{model} is not sent disabled");
    }
    request.model = "claude-sonnet-5-5".into();
    assert_eq!(support::body(&request)["thinking"], serde_json::json!({"type": "between_tools"}));
}

/// Opus 5.5 and the Fable and Mythos models refuse every value that turns thinking off.
#[test]
fn thinking_off_fails_before_sending_for_a_model_that_cannot_turn_it_off() {
    let mut request = request(vec![user(vec![Part::Text("hi".into())])]);
    request.options.thinking = Thinking::Off;
    for model in ["claude-opus-5-5", "claude-fable-5-2", "claude-mythos-5-1", "model-a"] {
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
    let wire = support::wire()
        .with_adaptive_thinking_models(["my-opus-deployment"])
        .with_thinking_off_models([("my-sonnet-deployment", ThinkingOff::BetweenTools)]);
    let body = |request: &craft_chat::Request| -> serde_json::Value {
        let mut body = Vec::new();
        wire.encode(request, &mut body).unwrap();
        serde_json::from_slice(&body).unwrap()
    };
    request.model = "my-sonnet-deployment".into();
    assert_eq!(body(&request)["thinking"]["type"], "between_tools");
    request.model = "my-opus-deployment".into();
    assert!(body(&request).get("thinking").is_none(), "an adaptive model is sent a thinking field with thinking off");
    request.model = "claude-sonnet-5".into();
    assert!(wire.encode(&request, &mut Vec::new()).is_err(), "a model left off the caller's list is still turned off");
}

#[test]
fn a_breakpoint_goes_on_its_system_block_and_the_last_block_that_is_not_reasoning() {
    let thinking = Opaque::new(PROVIDER, "", br#"{"type":"thinking","thinking":"t","signature":"s"}"#.to_vec());
    let mut request = request(vec![Message {
        role: Role::Assistant,
        parts: vec![
            Part::Text("first".into()),
            Part::ToolCall { id: "c1".into(), name: "read".into(), arguments: "{}".into() },
            Part::Opaque(thinking),
        ],
        cache: CacheHint::Breakpoint,
    }]);
    request.system =
        vec![SystemBlock { text: "rules".into(), cache: CacheHint::None }, SystemBlock { text: "more rules".into(), cache: CacheHint::Breakpoint }];
    let json = support::body(&request);
    let marked = |blocks: &serde_json::Value| -> Vec<bool> { blocks.as_array().unwrap().iter().map(|b| b.get("cache_control").is_some()).collect() };
    assert_eq!(marked(&json["system"]), [false, true]);
    assert_eq!(marked(&json["messages"][0]["content"]), [false, true, false]);
}

#[test]
fn reasoning_from_another_provider_is_left_out() {
    let other = Opaque::new("other-provider", "", br#"{"type":"thinking","thinking":"t","signature":"s"}"#.to_vec());
    let own = Opaque::new(PROVIDER, "", br#"{"type":"redacted_thinking","data":"ZGF0YQ=="}"#.to_vec());
    let request = request(vec![Message {
        role: Role::Assistant,
        parts: vec![Part::Opaque(other), Part::Opaque(own), Part::Text("reply".into())],
        cache: CacheHint::None,
    }]);
    let content = &support::body(&request)["messages"][0]["content"];
    let types: Vec<&str> = content.as_array().unwrap().iter().map(|b| b["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["redacted_thinking", "text"]);
}

#[test]
fn a_message_holding_only_another_providers_reasoning_is_left_out() {
    let other = Opaque::new("other-provider", "", br#"{"type":"thinking","thinking":"t","signature":"s"}"#.to_vec());
    let request = request(vec![
        user(vec![Part::Text("first".into())]),
        Message { role: Role::Assistant, parts: vec![Part::Opaque(other)], cache: CacheHint::None },
        user(vec![Part::Text("second".into())]),
    ]);
    let json = support::body(&request);
    let texts: Vec<&str> = json["messages"].as_array().unwrap().iter().map(|m| m["content"][0]["text"].as_str().unwrap()).collect();
    assert_eq!(texts, ["first", "second"], "a message with no content is sent");
}

#[test]
fn empty_text_and_empty_system_blocks_are_left_out() {
    let mut request = request(vec![
        user(vec![Part::Text("first".into()), Part::Text(String::new())]),
        Message { role: Role::Assistant, parts: vec![Part::Text(String::new())], cache: CacheHint::Breakpoint },
        user(vec![Part::Text("second".into())]),
    ]);
    request.messages[0].cache = CacheHint::Breakpoint;
    request.system = vec![
        SystemBlock { text: String::new(), cache: CacheHint::Breakpoint },
        SystemBlock { text: "rules".into(), cache: CacheHint::None },
        SystemBlock { text: String::new(), cache: CacheHint::Breakpoint },
        SystemBlock { text: "more rules".into(), cache: CacheHint::None },
    ];
    let json = support::body(&request);
    let system: Vec<(&str, bool)> =
        json["system"].as_array().unwrap().iter().map(|b| (b["text"].as_str().unwrap(), b.get("cache_control").is_some())).collect();
    assert_eq!(system, [("rules", true), ("more rules", false)], "an empty system block is sent or its breakpoint is lost");
    let messages = json["messages"].as_array().unwrap();
    let texts: Vec<Vec<&str>> =
        messages.iter().map(|m| m["content"].as_array().unwrap().iter().map(|b| b["text"].as_str().unwrap()).collect()).collect();
    assert_eq!(texts, [vec!["first"], vec!["second"]], "an empty text block is sent");
    assert!(messages[0]["content"][0].get("cache_control").is_some(), "the breakpoint is lost with the empty block it was on");

    request.system = vec![SystemBlock { text: String::new(), cache: CacheHint::Breakpoint }];
    assert!(support::body(&request).get("system").is_none(), "a system prompt of empty blocks is sent");
}

#[test]
fn a_document_in_an_assistant_message_fails_before_sending() {
    let document =
        Part::File(FileRef { kind: FileKind::Document, media_type: "application/pdf".into(), source: FileSource::Uploaded("file_A1".into()) });
    let image = Part::File(FileRef { kind: FileKind::Image, media_type: "image/png".into(), source: FileSource::Uploaded("file_B2".into()) });
    let assistant = |part: Part| request(vec![Message { role: Role::Assistant, parts: vec![part], cache: CacheHint::None }]);
    assert!(matches!(encode_err(&assistant(document.clone())), CallError::Invalid { status: None, .. }));
    assert!(support::wire().encode(&assistant(image), &mut Vec::new()).is_ok(), "an image in an assistant message is refused");
    let older = support::wire().with_version("2023-06-01");
    assert!(older.encode(&assistant(document), &mut Vec::new()).is_ok(), "an older API version refuses the document");
}

#[test]
fn damaged_reasoning_blocks_fail_before_sending() {
    for data in [&b"not json"[..], br#"{"type":"text","text":"x"}"#, br#"["thinking"]"#, b"\xff{}"] {
        let request = request(vec![Message {
            role: Role::Assistant,
            parts: vec![Part::Opaque(Opaque::new(PROVIDER, "", data.to_vec()))],
            cache: CacheHint::None,
        }]);
        assert!(matches!(encode_err(&request), CallError::Invalid { status: None, .. }), "{}", String::from_utf8_lossy(data));
    }
}

#[test]
fn tool_calls_results_and_tools_carry_their_json() {
    let mut request = request(vec![
        Message {
            role: Role::Assistant,
            parts: vec![Part::ToolCall { id: "c1".into(), name: "read".into(), arguments: " {\"path\":\"a\"} ".into() }],
            cache: CacheHint::None,
        },
        user(vec![Part::ToolResult { call_id: "c1".into(), content: "no such file".into(), is_error: true }]),
        Message {
            role: Role::Assistant,
            parts: vec![Part::ToolCall { id: "c2".into(), name: "list".into(), arguments: String::new() }],
            cache: CacheHint::None,
        },
    ]);
    request.tools = vec![ToolDef { name: "read".into(), description: "Reads a file".into(), schema: r#"{"type":"object"}"#.into() }];
    let json = support::body(&request);
    let call = &json["messages"][0]["content"][0];
    assert_eq!((call["type"].as_str(), call["id"].as_str(), call["input"]["path"].as_str()), (Some("tool_use"), Some("c1"), Some("a")));
    let result = &json["messages"][1]["content"][0];
    assert_eq!((result["tool_use_id"].as_str(), result["is_error"].as_bool()), (Some("c1"), Some(true)));
    assert_eq!(json["messages"][2]["content"][0]["input"], serde_json::json!({}), "empty arguments are not an empty object");
    assert_eq!(json["tools"][0]["input_schema"]["type"], "object");
}

#[test]
fn arguments_or_schemas_that_are_not_objects_fail_before_sending() {
    for arguments in ["[1]", "{\"a\":", "\"text\"", "{} {}", "\u{a0}", "\u{b}"] {
        let request = request(vec![Message {
            role: Role::Assistant,
            parts: vec![Part::ToolCall { id: "c".into(), name: "n".into(), arguments: arguments.into() }],
            cache: CacheHint::None,
        }]);
        assert!(matches!(encode_err(&request), CallError::Invalid { .. }), "{arguments:?}");
    }
    let mut request = request(vec![]);
    request.tools = vec![ToolDef { name: "t".into(), description: String::new(), schema: "true".into() }];
    assert!(matches!(encode_err(&request), CallError::Invalid { .. }));
}

#[test]
fn files_are_sent_inline_as_base64_or_by_their_uploaded_id() {
    let bytes: Vec<u8> = (0..=255).collect();
    let request = request(vec![user(vec![
        Part::File(FileRef { kind: FileKind::Image, media_type: "image/png".into(), source: FileSource::Inline(bytes.clone()) }),
        Part::File(FileRef { kind: FileKind::Document, media_type: "application/pdf".into(), source: FileSource::Uploaded("file_abc".into()) }),
    ])]);
    let json = support::body(&request);
    let image = &json["messages"][0]["content"][0];
    assert_eq!(
        (image["type"].as_str(), image["source"]["type"].as_str(), image["source"]["media_type"].as_str()),
        (Some("image"), Some("base64"), Some("image/png"))
    );
    assert_eq!(STANDARD.decode(image["source"]["data"].as_str().unwrap()).unwrap(), bytes);
    let document = &json["messages"][0]["content"][1];
    assert_eq!(
        (document["type"].as_str(), document["source"]["type"].as_str(), document["source"]["file_id"].as_str()),
        (Some("document"), Some("file"), Some("file_abc"))
    );
}

#[test]
fn an_inline_text_document_is_sent_as_text_and_a_pdf_as_base64() {
    let text = |media_type: &str, bytes: &[u8]| {
        Part::File(FileRef { kind: FileKind::Document, media_type: media_type.into(), source: FileSource::Inline(bytes.to_vec()) })
    };
    let pdf = Part::File(FileRef { kind: FileKind::Document, media_type: "application/pdf".into(), source: FileSource::Inline(b"%PDF".to_vec()) });
    let json = support::body(&request(vec![user(vec![text("Text/Plain", "caf\u{e9} \"notes\"\n".as_bytes()), pdf])]));
    let source = &json["messages"][0]["content"][0]["source"];
    assert_eq!(
        (source["type"].as_str(), source["media_type"].as_str(), source["data"].as_str()),
        (Some("text"), Some("text/plain"), Some("caf\u{e9} \"notes\"\n"))
    );
    assert_eq!(json["messages"][0]["content"][1]["source"]["type"], "base64", "a PDF document is not sent as base64");
    let mut body = Vec::new();
    if support::wire().encode(&request(vec![user(vec![text("text/plain\r\n; charset=utf-8", b"notes")])]), &mut body).is_ok() {
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_ne!(json["messages"][0]["content"][0]["source"]["type"], "text", "a media type with a line break is sent as text");
    }
    for (media_type, data) in [
        ("text/plain; charset=utf-8", "notes"),
        ("text/plain; charset=utf-8 ", "notes"),
        ("text/plain; charset=utf-8\t", "notes"),
        ("text/plain \t;\t note*=draft \t;; charset=UTF8", "caf\u{e9}"),
        (r#"text/plain; note="draft; charset=latin1"; charset=utf-8"#, "caf\u{e9}"),
        (r#"text/plain; note="draft\"; charset=latin1"; charset="ut\f-8""#, "caf\u{e9}"),
        ("text/plain; charset=us-ascii", "notes"),
        ("text/plain; charset=us-ascii; charset=us-ascii", "notes"),
    ] {
        let json = support::body(&request(vec![user(vec![text(media_type, data.as_bytes())])]));
        let source = &json["messages"][0]["content"][0]["source"];
        assert_eq!((source["type"].as_str(), source["data"].as_str()), (Some("text"), Some(data)), "{media_type}");
    }
    let latin1 = text(r#"text/plain; charset="ISO-8859-1""#, b"notes");
    assert!(matches!(encode_err(&request(vec![user(vec![latin1])])), CallError::Invalid { status: None, .. }), "another charset is read as UTF-8");
    for media_type in [
        "text/plain; charset",
        "text/plain; charset=",
        r#"text/plain; charset="""#,
        "text/plain; charset=utf-8; CHARSET",
        r#"text/plain; note="draft; charset=latin1"#,
        r#"text/plain; "charset"=ISO-8859-1"#,
        "text/plain; char set=utf-8",
        "text/plain; charset=utf 8",
        "text/plain; =utf-8",
        "text/plain ; charset = utf-8",
        "text/plain; note= draft",
        r#"text/plain; note="""#,
        r#"text/plain; note="draft""review""#,
        "text/plain; note=\"draft\\\n\"",
    ] {
        assert!(
            matches!(encode_err(&request(vec![user(vec![text(media_type, b"notes")])])), CallError::Invalid { status: None, .. }),
            "{media_type}"
        );
    }
    for media_type in ["text/plain; charset=us-ascii", "text/plain; charset=us-ascii; charset=us-ascii"] {
        let non_ascii = text(media_type, "caf\u{e9}".as_bytes());
        assert!(matches!(encode_err(&request(vec![user(vec![non_ascii])])), CallError::Invalid { status: None, .. }), "{media_type}");
    }
    assert!(matches!(encode_err(&request(vec![user(vec![text("Text/Plain", b"\xff\xfe")])])), CallError::Invalid { status: None, .. }));
}
