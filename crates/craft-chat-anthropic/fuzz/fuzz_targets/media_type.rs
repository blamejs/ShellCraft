#![no_main]

use craft_chat::{FileKind, FileRef, FileSource, Message, Part, Request, Role, WireFormat as _};
use craft_chat_anthropic::AnthropicWire;
use libfuzzer_sys::fuzz_target;

// The first zero byte separates the media type and the document bytes.
fuzz_target!(|data: &[u8]| {
    let mut parts = data.splitn(2, |&byte| byte == 0);
    let media_type = String::from_utf8_lossy(parts.next().unwrap_or_default()).into_owned();
    let bytes = parts.next().unwrap_or_default();
    let document = Part::File(FileRef { kind: FileKind::Document, media_type, source: FileSource::Inline(bytes.to_vec()) });
    let request = Request {
        model: "fuzz".into(),
        system: Vec::new(),
        messages: vec![Message { role: Role::User, parts: vec![document], cache: Default::default() }],
        tools: Vec::new(),
        options: Default::default(),
        session: craft_chat::SessionKey::new("fuzz"),
        credential: craft_chat::CredentialHandle::new(1),
    };
    let mut body = Vec::new();
    if AnthropicWire::new("fuzz").encode(&request, &mut body).is_ok() {
        assert!(serde_json::from_slice::<serde_json::Value>(&body).is_ok());
    }
});
