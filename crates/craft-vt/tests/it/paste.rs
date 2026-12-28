use craft_vt::paste::{PasteEncoder, PasteMode};

fn encode(text: &str, mode: PasteMode, capacity: usize) -> Option<Vec<u8>> {
    let mut encoder = PasteEncoder::new(text, mode);
    let mut output = vec![0; capacity];
    let mut encoded = Vec::new();
    for _ in 0..text.len() + 13 {
        let progress = encoder.fill(&mut output);
        encoded.extend_from_slice(&output[..progress.written]);
        if progress.finished {
            return Some(encoded);
        }
    }
    None
}

#[test]
fn line_endings_and_paste_markers_survive_every_output_capacity() {
    let text = "é\r\n日本語\ncd\r\t\u{000c}";
    for capacity in 1..=24 {
        assert_eq!(encode(text, PasteMode::Plain, capacity).as_deref(), Some("é\r日本語\rcd\r\t\u{000c}".as_bytes()));
        assert_eq!(encode(text, PasteMode::Bracketed, capacity).as_deref(), Some("\x1b[200~é\r日本語\rcd\r\t\u{000c}\x1b[201~".as_bytes()));
    }
}

#[test]
fn stripped_controls_produce_no_frames_and_cannot_delay_a_step() {
    let mut encoder = PasteEncoder::new("\0\u{001b}\u{0007}", PasteMode::Bracketed);
    let mut output = [0; 2];
    let first = encoder.fill(&mut output);
    assert_eq!(first.written, 0);
    assert!(!first.finished);
    let second = encoder.fill(&mut output);
    assert_eq!(second.written, 0);
    assert!(second.finished);
    assert_eq!(encode("\0\u{001b}alpha\u{0007}", PasteMode::Bracketed, 3).as_deref(), Some(b"\x1b[200~alpha\x1b[201~".as_slice()));
}

#[test]
fn an_empty_output_buffer_preserves_the_encoder_position() {
    let mut encoder = PasteEncoder::new("x", PasteMode::Bracketed);
    let zero = encoder.fill(&mut []);
    assert_eq!(zero.written, 0);
    assert!(!zero.finished);
    let mut output = [0; 13];
    let progress = encoder.fill(&mut output);
    assert_eq!(progress.written, 13);
    assert!(progress.finished);
    assert_eq!(&output, b"\x1b[200~x\x1b[201~");
    let done = encoder.fill(&mut output);
    assert_eq!(done.written, 0);
    assert!(done.finished);
}
