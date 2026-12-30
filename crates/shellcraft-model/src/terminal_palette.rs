//! Imports terminal color schemes stored as an XML or binary property list.

use std::collections::{BTreeMap, btree_map::Entry};
use std::fmt;

use craft_plist::{FormatError, Limits, Value, parse_binary_with_limits, parse_xml_with_limits};

/// The maximum size in bytes of a palette property list.
pub const MAX_PALETTE_BYTES: usize = 256 * 1024;

const LIMITS: Limits =
    Limits { max_input_bytes: MAX_PALETTE_BYTES, max_objects: 4096, max_nodes: 4096, max_depth: 16, max_expanded_bytes: MAX_PALETTE_BYTES * 4 };

/// The terminal element affected by an imported color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PaletteSlot {
    /// One of the 16 standard ANSI colors.
    Ansi(u8),
    /// Default terminal text.
    Foreground,
    /// Default terminal background.
    Background,
    /// Default bold text when given its own color.
    Bold,
    /// Cursor fill.
    Cursor,
    /// Text inside the cursor.
    CursorText,
    /// Selected background.
    Selection,
    /// Selected text.
    SelectedText,
    /// Hyperlinks.
    Link,
    /// Underlined text when given its own color.
    Underline,
    /// A terminal session badge.
    Badge,
}

impl PaletteSlot {
    fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "Foreground Color" => Self::Foreground,
            "Background Color" => Self::Background,
            "Bold Color" => Self::Bold,
            "Cursor Color" => Self::Cursor,
            "Cursor Text Color" => Self::CursorText,
            "Selection Color" => Self::Selection,
            "Selected Text Color" => Self::SelectedText,
            "Link Color" => Self::Link,
            "Underline Color" => Self::Underline,
            "Badge Color" => Self::Badge,
            _ => {
                let index: u8 = key.strip_prefix("Ansi ")?.strip_suffix(" Color")?.parse().ok()?;
                return (index < 16).then_some(Self::Ansi(index));
            }
        })
    }
}

/// A declared color before any renderer color-space conversion.
#[derive(Debug, Clone, PartialEq)]
pub struct PaletteColor {
    /// Red, green, blue and alpha, each normalized to the inclusive range zero to one.
    pub rgba: [f64; 4],
    /// The file's color-space name, when it declares one.
    pub color_space: Option<String>,
}

/// A palette containing the colors explicitly provided by the source.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedPalette {
    colors: BTreeMap<PaletteSlot, PaletteColor>,
}

impl ImportedPalette {
    /// Looks up an explicitly defined slot. A partial palette leaves missing slots unset.
    #[must_use]
    pub fn color(&self, slot: PaletteSlot) -> Option<&PaletteColor> {
        self.colors.get(&slot)
    }

    /// Visits the explicitly defined slots in order.
    pub fn colors(&self) -> impl Iterator<Item = (PaletteSlot, &PaletteColor)> {
        self.colors.iter().map(|(slot, color)| (*slot, color))
    }
}

/// Why a property list could not be imported as a color scheme.
#[derive(Debug)]
pub enum PaletteImportError {
    /// The shared reader rejected the property list.
    PropertyList(FormatError),
    /// The top-level property list value was not a dictionary.
    NotDictionary,
    /// The property list contained no supported color fields.
    NoColors,
    /// Two entries matched the same supported color slot.
    DuplicateColor(String),
    /// A recognized color had an invalid dictionary or field.
    InvalidColor {
        /// The recognized color key.
        color: String,
        /// The invalid, duplicate, or missing field.
        field: &'static str,
    },
}

impl fmt::Display for PaletteImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PropertyList(error) => error.fmt(f),
            Self::NotDictionary => f.write_str("expected a color scheme dictionary"),
            Self::NoColors => f.write_str("the property list contains no recognized terminal colors"),
            Self::DuplicateColor(key) => write!(f, "color slot is defined more than once: {key}"),
            Self::InvalidColor { color, field } => write!(f, "invalid {field} in color {color}"),
        }
    }
}

impl std::error::Error for PaletteImportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::PropertyList(error) => Some(error),
            _ => None,
        }
    }
}

/// Reads a bounded palette, preserving its components and color-space names.
///
/// Missing alpha defaults to one. Unrelated entries are ignored. No missing color slot is filled in.
///
/// # Errors
///
/// Returns an error if the file is malformed, exceeds its resource bounds, or contains an invalid recognized color.
pub fn import_property_list_palette(data: &[u8]) -> Result<ImportedPalette, PaletteImportError> {
    let value = if data.starts_with(b"bplist") { parse_binary_with_limits(data, LIMITS) } else { parse_xml_with_limits(data, LIMITS) }
        .map_err(PaletteImportError::PropertyList)?;
    let Value::Dict(entries) = value else { return Err(PaletteImportError::NotDictionary) };
    let mut colors = BTreeMap::new();
    for (key, value) in entries {
        let Some(slot) = PaletteSlot::from_key(&key) else { continue };
        match colors.entry(slot) {
            Entry::Occupied(_) => return Err(PaletteImportError::DuplicateColor(key)),
            Entry::Vacant(entry) => entry.insert(read_color(&key, &value)?),
        };
    }
    if colors.is_empty() {
        return Err(PaletteImportError::NoColors);
    }
    Ok(ImportedPalette { colors })
}

fn read_color(key: &str, value: &Value) -> Result<PaletteColor, PaletteImportError> {
    let Value::Dict(entries) = value else { return Err(invalid(key, "color dictionary")) };
    let rgba = [
        component(entries, key, "Red Component", None)?,
        component(entries, key, "Green Component", None)?,
        component(entries, key, "Blue Component", None)?,
        component(entries, key, "Alpha Component", Some(1.0))?,
    ];
    let color_space = match field(entries, key, "Color Space")? {
        Some(Value::String(name)) => Some(name.clone()),
        None => None,
        Some(_) => return Err(invalid(key, "Color Space")),
    };
    Ok(PaletteColor { rgba, color_space })
}

fn component(entries: &[(String, Value)], key: &str, name: &'static str, default: Option<f64>) -> Result<f64, PaletteImportError> {
    match field(entries, key, name)? {
        Some(Value::Integer(0)) => Ok(0.0),
        Some(Value::Integer(1)) => Ok(1.0),
        Some(Value::Real(value)) if (0.0..=1.0).contains(value) => Ok(*value),
        None => default.ok_or_else(|| invalid(key, name)),
        Some(_) => Err(invalid(key, name)),
    }
}

fn field<'a>(entries: &'a [(String, Value)], key: &str, name: &'static str) -> Result<Option<&'a Value>, PaletteImportError> {
    let mut values = entries.iter().filter_map(|(field_name, value)| (field_name == name).then_some(value));
    let found = values.next();
    if values.next().is_some() {
        return Err(invalid(key, name));
    }
    Ok(found)
}

fn invalid(key: &str, field: &'static str) -> PaletteImportError {
    PaletteImportError::InvalidColor { color: key.to_owned(), field }
}

#[cfg(test)]
mod tests {
    use super::{MAX_PALETTE_BYTES, PaletteColor, PaletteImportError, PaletteSlot, import_property_list_palette};
    use craft_plist::FormatError;

    const SIMPLE_COLOR: &str = "<key>Red Component</key><real>0.25</real>\
        <key>Green Component</key><integer>1</integer><key>Blue Component</key><integer>0</integer>";

    fn plist(body: &str) -> String {
        format!(r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0">{body}</plist>"#)
    }

    #[test]
    fn imports_original_xml_and_binary_schemes_with_identical_values() {
        let xml = include_bytes!("../tests/fixtures/import/terminal-palette.xml");
        let binary = include_bytes!("../tests/fixtures/import/terminal-palette.binplist");
        let parsed = import_property_list_palette(xml).unwrap();
        assert_eq!(parsed, import_property_list_palette(binary).unwrap());
        assert_eq!(parsed.colors().count(), 20);
        assert_eq!(parsed.color(PaletteSlot::Ansi(0)).unwrap().rgba, [0.03125, 0.0625, 0.09375, 1.0]);
        assert_eq!(parsed.color(PaletteSlot::Ansi(15)).unwrap().rgba, [0.5, 0.53125, 0.5625, 1.0]);
        assert_eq!(
            parsed.color(PaletteSlot::Background),
            Some(&PaletteColor { rgba: [0.125, 0.25, 0.375, 0.875], color_space: Some("Display P3".into()) })
        );
        assert_eq!(parsed.color(PaletteSlot::Foreground).unwrap().rgba, [1.0, 1.0, 0.0, 1.0]);
        assert_eq!(parsed.color(PaletteSlot::CursorText).unwrap().color_space, None);
    }

    #[test]
    fn imports_partial_schemes_without_inventing_omitted_colors() {
        let source = plist(&format!("<dict><key>Ansi 2 Color</key><dict>{SIMPLE_COLOR}</dict></dict>"));
        let palette = import_property_list_palette(source.as_bytes()).unwrap();
        assert_eq!(palette.colors().count(), 1);
        assert_eq!(palette.color(PaletteSlot::Ansi(2)).unwrap().rgba, [0.25, 1.0, 0.0, 1.0]);
        assert_eq!(palette.color(PaletteSlot::Foreground), None);
        assert_eq!(palette.color(PaletteSlot::Ansi(16)), None);
    }

    #[test]
    fn distinguishes_invalid_schemes_and_bounded_input() {
        let out_of_range =
            plist(&format!("<dict><key>Foreground Color</key><dict>{SIMPLE_COLOR}<key>Alpha Component</key><real>1.25</real></dict></dict>"));
        assert!(matches!(
            import_property_list_palette(out_of_range.as_bytes()),
            Err(PaletteImportError::InvalidColor { field: "Alpha Component", .. })
        ));
        let missing = plist("<dict><key>Cursor Color</key><dict><key>Red Component</key><integer>0</integer></dict></dict>");
        assert!(matches!(import_property_list_palette(missing.as_bytes()), Err(PaletteImportError::InvalidColor { field: "Green Component", .. })));
        let duplicate =
            plist(&format!("<dict><key>Ansi 2 Color</key><dict>{SIMPLE_COLOR}</dict><key>Ansi 2 Color</key><dict>{SIMPLE_COLOR}</dict></dict>"));
        assert!(matches!(import_property_list_palette(duplicate.as_bytes()), Err(PaletteImportError::DuplicateColor(key)) if key == "Ansi 2 Color"));
        let unknown = plist("<dict><key>Title</key><string>Palette</string></dict>");
        assert!(matches!(import_property_list_palette(unknown.as_bytes()), Err(PaletteImportError::NoColors)));
        let array = plist("<array><integer>0</integer></array>");
        assert!(matches!(import_property_list_palette(array.as_bytes()), Err(PaletteImportError::NotDictionary)));
        assert!(matches!(import_property_list_palette(b"bplist00\0"), Err(PaletteImportError::PropertyList(_))));
        let oversized = vec![b' '; MAX_PALETTE_BYTES + 1];
        assert!(matches!(import_property_list_palette(&oversized), Err(PaletteImportError::PropertyList(FormatError::TooLarge(_)))));
    }
}
