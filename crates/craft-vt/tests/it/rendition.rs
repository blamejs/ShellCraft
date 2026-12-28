use craft_vt::rendition::{Color, Rendition, Underline};
use craft_vt::{Parser, SgrParams, Sink};

#[derive(Default)]
struct StyledText {
    style: Rendition,
    printed: Vec<(char, Rendition)>,
}

impl Sink for StyledText {
    fn print(&mut self, character: char) {
        self.printed.push((character, self.style));
    }

    fn carriage_return(&mut self) {}
    fn line_feed(&mut self) {}
    fn backspace(&mut self) {}
    fn tab(&mut self) {}

    fn graphic_rendition(&mut self, params: SgrParams<'_>) {
        self.style.apply(params);
    }
}

#[test]
fn ordered_rendition_groups_apply_across_every_stream_split() {
    let bytes = b"\x1b[1;2;3;4:3;5;7;8;9;38:2::20:40:60;48;5;220;58;2;12;34;56ma\x1b[22;23;24;25;27;28;29;39;49;59mb";
    let style = Rendition {
        foreground: Color::Rgb([20, 40, 60]),
        background: Color::Indexed(220),
        underline_color: Color::Rgb([12, 34, 56]),
        underline: Underline::Curly,
        bold: true,
        faint: true,
        italic: true,
        blink: true,
        inverse: true,
        hidden: true,
        strikethrough: true,
    };
    for split in 0..=bytes.len() {
        let mut parser = Parser::new();
        let mut screen = StyledText::default();
        let (first, rest) = bytes.split_at(split);
        parser.advance(&mut screen, first);
        parser.advance(&mut screen, rest);
        assert_eq!(screen.printed, [('a', style), ('b', Rendition::default())], "split at {split}");
    }
}

#[test]
fn bright_palette_and_decoration_controls_preserve_independent_attributes() {
    let mut parser = Parser::new();
    let mut screen = StyledText::default();
    parser.advance(&mut screen, b"\x1b[31;44;1m\x1b[96;101;21m");
    assert_eq!(
        screen.style,
        Rendition { foreground: Color::Indexed(14), background: Color::Indexed(9), underline: Underline::Double, bold: true, ..Rendition::default() }
    );
    parser.advance(&mut screen, b"\x1b[4:4m");
    assert_eq!(screen.style.underline, Underline::Dotted);
    parser.advance(&mut screen, b"\x1b[4:5;58:5:255m");
    assert_eq!(screen.style.underline, Underline::Dashed);
    assert_eq!(screen.style.underline_color, Color::Indexed(255));
    parser.advance(&mut screen, b"\x1b[4:20m");
    assert_eq!(screen.style.underline, Underline::Dashed);
    parser.advance(&mut screen, b"\x1b[4:0m");
    assert_eq!(screen.style.underline, Underline::None);
    assert_eq!(screen.style.underline_color, Color::Indexed(255));
    parser.advance(&mut screen, b"\x1b[m");
    assert_eq!(screen.style, Rendition::default());
}

#[test]
fn malformed_color_channels_do_not_leak_into_attributes() {
    let mut parser = Parser::new();
    let mut screen = StyledText::default();
    parser.advance(&mut screen, b"\x1b[31;48:2:8:9:10;58:5:200m\x1b[38;2;300;1;4;3;58:5:999;48:2:0:1:2:300;7m");
    let expected = Rendition {
        foreground: Color::Indexed(1),
        background: Color::Rgb([8, 9, 10]),
        underline_color: Color::Indexed(200),
        italic: true,
        inverse: true,
        ..Rendition::default()
    };
    assert_eq!(screen.style, expected);
    parser.advance(&mut screen, b"\x1b[38;2;1;4m\x1b[38:2:1:2m\x1b[?31m");
    assert_eq!(screen.style, expected);
    parser.advance(&mut screen, b"\x1b[48:2:1:0:128:255:99m\x1b[38;5;255m");
    assert_eq!(screen.style, Rendition { foreground: Color::Indexed(255), background: Color::Rgb([0, 128, 255]), ..expected });
}
