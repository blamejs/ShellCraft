//! Tests of `craft-vt`'s actions, through its public API.

mod paste;
mod rendition;

use craft_testkit::hostile::{HammerConfig, hammer};
use craft_vt::rendition::Rendition;
use craft_vt::{Parser, Query, ScreenControl, SgrParams, Sink};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Print(char),
    Repeat(u16),
    CarriageReturn,
    LineFeed,
    Backspace,
    Tab,
    Query(Query),
    HardReset,
    SoftReset,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Record {
    actions: Vec<Action>,
    rendition: Rendition,
    changes: Vec<Rendition>,
}

impl Sink for Record {
    fn repeat_graphic(&mut self, count: u16) {
        self.actions.push(Action::Repeat(count));
    }
    fn print(&mut self, c: char) {
        self.actions.push(Action::Print(c));
    }
    fn carriage_return(&mut self) {
        self.actions.push(Action::CarriageReturn);
    }
    fn line_feed(&mut self) {
        self.actions.push(Action::LineFeed);
    }
    fn backspace(&mut self) {
        self.actions.push(Action::Backspace);
    }
    fn tab(&mut self) {
        self.actions.push(Action::Tab);
    }
    fn graphic_rendition(&mut self, params: SgrParams<'_>) {
        self.rendition.apply(params);
        self.changes.push(self.rendition);
    }
    fn query(&mut self, query: Query) {
        self.actions.push(Action::Query(query));
    }
    fn screen_control(&mut self, control: ScreenControl) {
        match control {
            ScreenControl::HardReset => self.actions.push(Action::HardReset),
            ScreenControl::SoftReset => self.actions.push(Action::SoftReset),
            _ => {}
        }
    }
}

/// The actions for `chunks`, given to one parser one after another.
fn actions(chunks: &[&[u8]]) -> Vec<Action> {
    record(chunks).actions
}

fn record(chunks: &[&[u8]]) -> Record {
    let mut parser = Parser::new();
    let mut record = Record::default();
    for chunk in chunks {
        parser.advance(&mut record, chunk);
    }
    record
}

/// The printed text of `actions`.
fn text(actions: &[Action]) -> String {
    actions.iter().filter_map(|a| if let Action::Print(c) = a { Some(*c) } else { None }).collect()
}

/// Every C0 control, DEL and every C1 control: characters that a terminal never prints.
fn is_control(c: char) -> bool {
    matches!(c, '\0'..='\x1f' | '\x7f'..='\u{9f}')
}

/// Text, the four controls, VT and FF, SGR and other sequences, controls that are dropped (a C1
/// control written as UTF-8 among them), and characters of two, three and four bytes.
const MIXED: &[u8] = b"$ ls\r\n\x1b[1;34mbin\x1b[0m\tdocs\x08\x08s\r\n\
\x1b[38;2;255;128;0mor\x1b[38:2::0:128:255mange\x1b[m caf\xc3\xa9 \xe2\x86\x92 \xf0\x9f\xa6\xa6\r\n\
\x1b]0;title\x07\x1b]2;other\x1b\\\x1b[2J\x1b[H\x1b7\x1b8\x1bPq#0;2;0;0;0\x1b\\\x07\x00\x0b\x0c\x7f\xc2\x85end";

#[test]
fn text_and_the_four_controls_arrive_in_order() {
    let got = actions(&[b"ab\rc\nd\x08e\tf"]);
    let want = [
        Action::Print('a'),
        Action::Print('b'),
        Action::CarriageReturn,
        Action::Print('c'),
        Action::LineFeed,
        Action::Print('d'),
        Action::Backspace,
        Action::Print('e'),
        Action::Tab,
        Action::Print('f'),
    ];
    assert_eq!(got, want);
}

#[test]
fn sgr_sequences_leave_only_the_text_around_them() {
    let got = actions(&[b"a\x1b[1;31mb\x1b[0mc\x1b[38:2::255:0:0md\x1b[m\x1b[38;5;196;48;5;21me"]);
    assert_eq!(got, "abcde".chars().map(Action::Print).collect::<Vec<_>>());
}

#[test]
fn rendition_retains_parameter_groups_between_text_even_when_split() {
    #[derive(Debug, PartialEq, Eq)]
    enum Event {
        Text(char),
        Rendition(Vec<Vec<u16>>),
    }

    #[derive(Default)]
    struct Styled(Vec<Event>);

    impl Sink for Styled {
        fn print(&mut self, c: char) {
            self.0.push(Event::Text(c));
        }
        fn carriage_return(&mut self) {}
        fn line_feed(&mut self) {}
        fn backspace(&mut self) {}
        fn tab(&mut self) {}
        fn graphic_rendition(&mut self, params: SgrParams<'_>) {
            self.0.push(Event::Rendition(params.groups().map(<[u16]>::to_vec).collect()));
        }
    }

    let bytes = b"A\x1b[1;38:2::16:32:48mB\x1b[48;5;17m\x1b[mC\x1b[>4;2m\x1b[?25h\x1b[2 mD";
    let expected = [
        Event::Text('A'),
        Event::Rendition(vec![vec![1], vec![38, 2, 0, 16, 32, 48]]),
        Event::Text('B'),
        Event::Rendition(vec![vec![48], vec![5], vec![17]]),
        Event::Rendition(vec![vec![0]]),
        Event::Text('C'),
        Event::Text('D'),
    ];

    for split in 0..=bytes.len() {
        let mut parser = Parser::new();
        let mut styled = Styled::default();
        let (first, last) = bytes.split_at(split);
        parser.advance(&mut styled, first);
        parser.advance(&mut styled, last);
        assert_eq!(styled.0, expected, "split at {split}");
    }
}

#[test]
fn other_sequences_and_controls_leave_only_the_text() {
    let got = actions(&[MIXED]);
    assert_eq!(text(&got), "$ lsbindocssorange caf\u{e9} \u{2192} \u{1f9a6}end");
    let controls = got.iter().filter(|a| !matches!(a, Action::Print(_))).count();
    assert_eq!(controls, 11, "three CR LF pairs, a tab, two backspaces, VT and FF: {got:?}");
}

#[test]
fn next_line_and_terminal_id_arrive_in_order_across_reads() {
    let bytes = b"a\x1bEb\x1bZc\x1bDd\x1b Ee\x1b Zf";
    let expected = [
        Action::Print('a'),
        Action::CarriageReturn,
        Action::LineFeed,
        Action::Print('b'),
        Action::Query(Query::PrimaryDeviceAttributes),
        Action::Print('c'),
        Action::LineFeed,
        Action::Print('d'),
        Action::Print('e'),
        Action::Print('f'),
    ];
    for split in 0..=bytes.len() {
        let (head, tail) = bytes.split_at(split);
        assert_eq!(actions(&[head, tail]), expected, "split at {split}");
    }
}

#[test]
fn terminal_queries_arrive_in_order_at_every_read_boundary() {
    let bytes = b"a\x1b[c\x1b[0cb\x1b[5n\x1b[6n\x1b[?6n\x1b]11;?\x07c\x1b]11;?\x1b\\d";
    let expected = [
        Action::Print('a'),
        Action::Query(Query::PrimaryDeviceAttributes),
        Action::Query(Query::PrimaryDeviceAttributes),
        Action::Print('b'),
        Action::Query(Query::DeviceStatus),
        Action::Query(Query::CursorPosition),
        Action::Query(Query::ExtendedCursorPosition),
        Action::Query(Query::BackgroundColor(craft_vt::OscTerminator::Bell)),
        Action::Print('c'),
        Action::Query(Query::BackgroundColor(craft_vt::OscTerminator::StringTerminator)),
        Action::Print('d'),
    ];
    for split in 0..=bytes.len() {
        let (head, tail) = bytes.split_at(split);
        assert_eq!(actions(&[head, tail]), expected, "split at {split}");
    }
}

#[test]
fn replies_other_queries_and_aborted_strings_do_not_report_queries() {
    let bytes = b"a\x1b[1c\x1b[0;0c\x1b[0:0c\x1b[>c\x1b[?1;2c\
        \x1b[0n\x1b[6;5n\x1b[6:0n\x1b[?5n\x1b[6 n\x1b[1;1R\
        \x1b]10;?\x07\x1b]11;#ff0000\x07\x1b]11;?;?\x07\
        \x1b]11;?\x18\x1b]11;?\x1a\x1b]11;?\x1b[0m\x1b]11;?\x1b\x1b\\b";
    assert_eq!(actions(&[bytes]), [Action::Print('a'), Action::Print('b')]);
    for (index, byte) in bytes.iter().enumerate() {
        let (head, tail) = bytes.split_at(index);
        assert_eq!(actions(&[head, tail]), [Action::Print('a'), Action::Print('b')], "split before {byte:#x} at {index}");
    }
}

#[test]
fn vt_and_ff_are_line_feeds() {
    let got = actions(&[b"a\x0bb\x0cc"]);
    let want = [Action::Print('a'), Action::LineFeed, Action::Print('b'), Action::LineFeed, Action::Print('c')];
    assert_eq!(got, want);
}

mod key_encoding {
    use craft_vt::keys::{CursorKey, CursorKeyMode, CursorModifiers, LegacyKey, encode_cursor_key, encode_legacy_key};

    #[test]
    fn unmodified_cursor_keys_follow_the_application_mode() {
        let modifiers = CursorModifiers::default();
        assert_eq!(encode_cursor_key(CursorKey::Up, CursorKeyMode::Normal, modifiers).as_bytes(), b"\x1b[A");
        assert_eq!(encode_cursor_key(CursorKey::Up, CursorKeyMode::Application, modifiers).as_bytes(), b"\x1bOA");
        assert_eq!(encode_cursor_key(CursorKey::Home, CursorKeyMode::Application, modifiers).as_bytes(), b"\x1bOH");
        assert_eq!(encode_cursor_key(CursorKey::End, CursorKeyMode::Normal, modifiers).as_bytes(), b"\x1b[F");
    }

    #[test]
    fn modified_cursor_keys_send_the_same_combination_in_either_mode() {
        let alt_control = CursorModifiers { shift: false, alt: true, control: true };
        let all = CursorModifiers { shift: true, ..alt_control };
        for mode in [CursorKeyMode::Normal, CursorKeyMode::Application] {
            assert_eq!(encode_cursor_key(CursorKey::Left, mode, alt_control).as_bytes(), b"\x1b[1;7D");
            assert_eq!(encode_cursor_key(CursorKey::End, mode, all).as_bytes(), b"\x1b[1;8F");
        }
    }

    #[test]
    fn plain_editing_and_function_keys_have_the_expected_sequences() {
        let cases: [(LegacyKey, &[u8]); 16] = [
            (LegacyKey::Insert, b"\x1b[2~"),
            (LegacyKey::Delete, b"\x1b[3~"),
            (LegacyKey::PageUp, b"\x1b[5~"),
            (LegacyKey::PageDown, b"\x1b[6~"),
            (LegacyKey::F1, b"\x1bOP"),
            (LegacyKey::F2, b"\x1bOQ"),
            (LegacyKey::F3, b"\x1bOR"),
            (LegacyKey::F4, b"\x1bOS"),
            (LegacyKey::F5, b"\x1b[15~"),
            (LegacyKey::F6, b"\x1b[17~"),
            (LegacyKey::F7, b"\x1b[18~"),
            (LegacyKey::F8, b"\x1b[19~"),
            (LegacyKey::F9, b"\x1b[20~"),
            (LegacyKey::F10, b"\x1b[21~"),
            (LegacyKey::F11, b"\x1b[23~"),
            (LegacyKey::F12, b"\x1b[24~"),
        ];
        for (key, expected) in cases {
            assert_eq!(encode_legacy_key(key, CursorModifiers::default()).as_bytes(), expected, "{key:?}");
        }
    }

    #[test]
    fn legacy_sequences_encode_all_modifier_combinations() {
        let cases = [
            (CursorModifiers { shift: true, alt: false, control: false }, b'2'),
            (CursorModifiers { shift: false, alt: true, control: false }, b'3'),
            (CursorModifiers { shift: true, alt: true, control: false }, b'4'),
            (CursorModifiers { shift: false, alt: false, control: true }, b'5'),
            (CursorModifiers { shift: true, alt: false, control: true }, b'6'),
            (CursorModifiers { shift: false, alt: true, control: true }, b'7'),
            (CursorModifiers { shift: true, alt: true, control: true }, b'8'),
        ];
        for (modifiers, parameter) in cases {
            assert_eq!(encode_legacy_key(LegacyKey::F3, modifiers).as_bytes(), &[0x1B, b'[', b'1', b';', parameter, b'R']);
            assert_eq!(encode_legacy_key(LegacyKey::Insert, modifiers).as_bytes(), &[0x1B, b'[', b'2', b';', parameter, b'~']);
            assert_eq!(encode_legacy_key(LegacyKey::F12, modifiers).as_bytes(), &[0x1B, b'[', b'2', b'4', b';', parameter, b'~']);
        }
    }
}

#[test]
fn resets_are_dispatched_in_order_at_each_read_boundary() {
    let bytes = b"a\x1bcB\x1b cC\x1b[!pD\x1b(cE\x1bcF\x1b[0!pG\x1b[1!pH\x1b[0;0!pI";
    let expected = [
        Action::Print('a'),
        Action::HardReset,
        Action::Print('B'),
        Action::Print('C'),
        Action::SoftReset,
        Action::Print('D'),
        Action::Print('E'),
        Action::HardReset,
        Action::Print('F'),
        Action::SoftReset,
        Action::Print('G'),
        Action::Print('H'),
        Action::Print('I'),
    ];
    for split in 0..=bytes.len() {
        let (head, tail) = bytes.split_at(split);
        assert_eq!(actions(&[head, tail]), expected, "split at {split}");
    }
}

#[test]
fn repeat_count_is_dispatched_without_choosing_graphic_eligibility() {
    let bytes = b"\x1b[bA\x1b[0b\x1b[3b\r\x1b[2b\x1b[31m\x1b[7b\x1b[65535b\x1b[1;2b\x1b[1:2b\x1b[?2b";
    let expected = [
        Action::Repeat(1),
        Action::Print('A'),
        Action::Repeat(1),
        Action::Repeat(3),
        Action::CarriageReturn,
        Action::Repeat(2),
        Action::Repeat(7),
        Action::Repeat(u16::MAX),
    ];
    for split in 0..=bytes.len() {
        let (head, tail) = bytes.split_at(split);
        assert_eq!(actions(&[head, tail]), expected, "split {split}");
    }
}

#[test]
fn bytes_that_are_not_utf_8_print_replacement_characters() {
    // A lone 0xFF and a three-byte character cut after two bytes print U+FFFD. A single 8-bit byte
    // from 0x80 to 0x9F is a C1 control and is dropped.
    let got = actions(&[b"\xffa\xe2\x82b\x85c"]);
    assert_eq!(text(&got), "\u{fffd}a\u{fffd}bc");
    assert_eq!(got.len(), 5, "{got:?}");
}

#[test]
fn output_eof_prints_one_replacement_for_the_truncated_printable_character() {
    for pending in [b"\xc2".as_slice(), b"\xe2\x98", b"\xf0\x9f\x90"] {
        let mut parser = Parser::new();
        let mut record = Record::default();
        parser.advance(&mut record, b"A");
        for byte in pending {
            parser.advance(&mut record, std::slice::from_ref(byte));
        }

        assert_eq!(record.actions, [Action::Print('A')]);
        parser.finish(&mut record);
        parser.finish(&mut record);
        assert_eq!(record.actions, [Action::Print('A'), Action::Print('\u{fffd}')]);
    }

    let mut parser = Parser::new();
    let mut record = Record::default();
    parser.advance(&mut record, b"\xe2\x98");
    parser.advance(&mut record, b"\x83");
    parser.finish(&mut record);
    assert_eq!(record.actions, [Action::Print('\u{2603}')]);
}

#[test]
fn output_eof_discards_incomplete_escape_and_control_strings() {
    for bytes in [b"\x1b[31".as_slice(), b"\x1b]11;?", b"\x1b]11;?\x1b", b"\x1b]0;\xe2\x98", b"\x1bP1q\xe2\x98", b"\x1bP1q\xe2\x98\x1b"] {
        let mut parser = Parser::new();
        let mut record = Record::default();
        parser.advance(&mut record, bytes);
        parser.finish(&mut record);
        assert_eq!(record, Record::default(), "{bytes:?}");

        parser.advance(&mut record, b"\\A");
        assert_eq!(record.actions, [Action::Print('\\'), Action::Print('A')], "{bytes:?}");
    }
}

#[test]
fn a_parser_is_send() {
    fn send<T: Send>() {}
    send::<Parser>();
}

#[test]
fn a_split_anywhere_gives_the_same_actions() {
    let whole = actions(&[MIXED]);
    for at in 0..=MIXED.len() {
        let (head, tail) = MIXED.split_at(at);
        assert_eq!(actions(&[head, tail]), whole, "split at byte {at}");
    }
    let bytes: Vec<&[u8]> = MIXED.chunks(1).collect();
    assert_eq!(actions(&bytes), whole, "one byte at a time");
}

#[test]
fn damaged_input_prints_no_control_and_splits_change_nothing() {
    hammer(&HammerConfig::new("craft-vt mixed output", 4_000), MIXED, |data| {
        let whole = record(&[data]);
        if let Some(c) = text(&whole.actions).chars().find(|c| is_control(*c)) {
            panic!("printed the control {c:?}");
        }
        let (head, tail) = data.split_at(data.len() / 2);
        assert_eq!(record(&[head, tail]), whole, "split in half");
        let bytes: Vec<&[u8]> = data.chunks(1).collect();
        assert_eq!(record(&bytes), whole, "one byte at a time");
    });
}
