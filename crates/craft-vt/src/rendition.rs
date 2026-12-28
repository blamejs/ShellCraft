//! Allocation-free decoding of terminal text attributes. Palette entries stay as indices so the
//! renderer can apply its current theme.

use crate::SgrParams;

/// A terminal's theme color, indexed palette color, or exact RGB color.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum Color {
    #[default]
    Default,
    Indexed(u8),
    Rgb([u8; 3]),
}

/// The underline drawn beneath text.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum Underline {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

impl Underline {
    fn from_parameter(value: u16) -> Option<Self> {
        Some(match value {
            0 => Self::None,
            1 => Self::Single,
            2 => Self::Double,
            3 => Self::Curly,
            4 => Self::Dotted,
            5 => Self::Dashed,
            _ => return None,
        })
    }
}

/// Attributes applied to subsequent text until another SGR control changes them.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Rendition {
    pub foreground: Color,
    pub background: Color,
    pub underline_color: Color,
    pub underline: Underline,
    pub bold: bool,
    pub faint: bool,
    pub italic: bool,
    pub blink: bool,
    pub inverse: bool,
    pub hidden: bool,
    pub strikethrough: bool,
}

impl Rendition {
    /// Applies supported SGR groups in order. Malformed extended colors leave the previous color
    /// in place. A semicolon color's channel parameters are consumed as part of that color.
    pub fn apply(&mut self, params: SgrParams<'_>) {
        let mut groups = params.groups();
        while let Some(group) = groups.next() {
            match group {
                [4, style] => {
                    self.underline = Underline::from_parameter(*style)
                        .unwrap_or_else(|| if self.underline == Underline::None { Underline::Single } else { self.underline });
                }
                [38, color @ ..] => self.foreground = extended_color(color, &mut groups).unwrap_or(self.foreground),
                [48, color @ ..] => self.background = extended_color(color, &mut groups).unwrap_or(self.background),
                [58, color @ ..] => self.underline_color = extended_color(color, &mut groups).unwrap_or(self.underline_color),
                [attribute] => self.attribute(*attribute),
                _ => {}
            }
        }
    }

    fn attribute(&mut self, attribute: u16) {
        match attribute {
            0 => *self = Self::default(),
            1 => self.bold = true,
            2 => self.faint = true,
            3 => self.italic = true,
            4 => self.underline = Underline::Single,
            5 => self.blink = true,
            7 => self.inverse = true,
            8 => self.hidden = true,
            9 => self.strikethrough = true,
            21 => self.underline = Underline::Double,
            22 => {
                self.bold = false;
                self.faint = false;
            }
            23 => self.italic = false,
            24 => self.underline = Underline::None,
            25 => self.blink = false,
            27 => self.inverse = false,
            28 => self.hidden = false,
            29 => self.strikethrough = false,
            30..=37 => self.foreground = Color::Indexed((attribute - 30) as u8),
            39 => self.foreground = Color::Default,
            40..=47 => self.background = Color::Indexed((attribute - 40) as u8),
            49 => self.background = Color::Default,
            59 => self.underline_color = Color::Default,
            90..=97 => self.foreground = Color::Indexed((attribute - 90 + 8) as u8),
            100..=107 => self.background = Color::Indexed((attribute - 100 + 8) as u8),
            _ => {}
        }
    }
}

fn extended_color<'a>(parameters: &[u16], groups: &mut impl Iterator<Item = &'a [u16]>) -> Option<Color> {
    match parameters {
        [5, index] => u8::try_from(*index).ok().map(Color::Indexed),
        [2, red, green, blue] | [2, _, red, green, blue, ..] => rgb(*red, *green, *blue),
        [] => match groups.next()? {
            [5] => channel(groups.next()?).map(Color::Indexed),
            [2] => {
                let red = groups.next().and_then(channel);
                let green = groups.next().and_then(channel);
                let blue = groups.next().and_then(channel);
                Some(Color::Rgb([red?, green?, blue?]))
            }
            _ => None,
        },
        _ => None,
    }
}

fn channel(group: &[u16]) -> Option<u8> {
    let [value] = group else { return None };
    u8::try_from(*value).ok()
}

fn rgb(red: u16, green: u16, blue: u16) -> Option<Color> {
    Some(Color::Rgb([u8::try_from(red).ok()?, u8::try_from(green).ok()?, u8::try_from(blue).ok()?]))
}
