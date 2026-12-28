#![no_main]

use craft_layered_file::{CommentSyntax, DeviceId, MarkerLine, Markers, Scope, read_file};
use libfuzzer_sys::fuzz_target;

// A file that reads back has no marker-shaped line in its parts, in either comment syntax.
fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let Ok(device) = DeviceId::parse("dev-1") else { return };
    for syntax in [CommentSyntax::Html, CommentSyntax::Hash] {
        let Ok(markers) = Markers::new("app", syntax) else { return };
        if let Ok(parts) = read_file(Scope::SharedBase, text, &device, &markers) {
            assert!(markers.check_text(&parts.before).is_ok() && markers.check_text(&parts.after).is_ok());
            assert!(parts.section.as_deref().is_none_or(|s| markers.check_text(s).is_ok()));
        }
        // The first line as a tag: one that is accepted gives markers that read back.
        if let Ok(markers) = Markers::new(text.lines().next().unwrap_or(""), syntax) {
            assert_eq!(markers.classify(&markers.begin(&device)), Some(MarkerLine::Begin(device.clone())));
            assert_eq!(markers.classify(&markers.end(&device)), Some(MarkerLine::End(device.clone())));
        }
    }
});
