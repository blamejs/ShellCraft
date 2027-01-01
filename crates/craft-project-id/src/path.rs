//! Absolute paths in POSIX and Windows styles, and paths relative to a project root.
//!
//! Paths are handled as text: `.` and `..` are resolved by removing names, not by asking the file
//! system, so a `..` after a symbolic link leads to the link's parent folder.

use std::fmt;
use std::hash::{Hash, Hasher};

/// The longest path text the parsers read, in bytes.
pub const MAX_PATH_BYTES: usize = 32 * 1024;

/// How a path is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PathStyle {
    /// `/` separates names, every absolute path starts at `/`, and names compare byte for byte.
    Posix,
    /// `\` or `/` separates names, an absolute path starts at a drive (`C:\`) or a share
    /// (`\\server\share`), and names compare by the uppercase table Windows uses for file names,
    /// so `é` and `É` are one name while `ı` and `I` are two.
    Windows,
}

impl PathStyle {
    /// The style of the machine the code runs on.
    pub const fn native() -> Self {
        if cfg!(windows) { Self::Windows } else { Self::Posix }
    }

    pub(crate) fn is_separator(self, c: char) -> bool {
        c == '/' || (self == Self::Windows && c == '\\')
    }
}

/// Why a path was not accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PathError {
    /// The path is empty.
    Empty,
    /// The path is longer than [`MAX_PATH_BYTES`].
    TooLong,
    /// The path holds a NUL character.
    Nul,
    /// The path is not absolute in its style. In the Windows style that includes `\dir`, which
    /// names no drive, and `C:dir`, which is relative to the drive's current folder.
    NotAbsolute,
    /// The path is a Windows device path (`\\.\`), a `\\?\` form other than a drive or a share,
    /// or a `\\?\` path with a name that means something else without the prefix (`.`, `..`, a
    /// trailing dot or space, a device name).
    Unsupported,
    /// A relative path starts with `/`.
    Absolute,
    /// A relative path leads above the folder it is relative to.
    Escapes,
    /// A relative path holds a `\`. Relative paths use `/` as their only separator.
    Backslash,
    /// A name cannot be used in a Windows path: it holds `<>:"|?*` or a character from U+0001 to U+001F, ends
    /// with a dot or a space, or is a device name such as `CON`, `COM1` or `LPT²`.
    NotRepresentable(String),
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the path is empty"),
            Self::TooLong => write!(f, "the path is longer than {MAX_PATH_BYTES} bytes"),
            Self::Nul => f.write_str("the path holds a NUL character"),
            Self::NotAbsolute => f.write_str("the path is not absolute"),
            Self::Unsupported => f.write_str("the path is a Windows device or namespace path, which is not supported"),
            Self::Absolute => f.write_str("the relative path starts with `/`"),
            Self::Escapes => f.write_str("the relative path leads above the folder it is relative to"),
            Self::Backslash => f.write_str("the relative path holds a `\\`; relative paths use `/` separators"),
            Self::NotRepresentable(name) => write!(f, "the name `{name}` cannot be used in a Windows path"),
        }
    }
}

impl std::error::Error for PathError {}

fn check_text(text: &str) -> Result<(), PathError> {
    if text.is_empty() {
        Err(PathError::Empty)
    } else if text.len() > MAX_PATH_BYTES {
        Err(PathError::TooLong)
    } else if text.contains('\0') {
        Err(PathError::Nul)
    } else {
        Ok(())
    }
}

/// Where an absolute path starts.
#[derive(Clone, Debug)]
enum Prefix {
    /// `/`.
    Root,
    /// A drive letter, stored in uppercase.
    Drive(char),
    /// `\\server\share`.
    Share { server: String, share: String },
}

/// An absolute path in one [`PathStyle`], with `.` and `..` resolved.
///
/// Two paths are equal when they have the same style and name the same location in it: in the
/// Windows style `C:\Work\App`, `c:/work/app` and `\\?\C:\work\app` are equal. `Hash` agrees with
/// equality. `Display` writes the path with the style's separator (`\` for Windows) and without a
/// `\\?\` prefix. It writes no trailing separator, except after a Windows name that ends with a dot
/// or a space, which keeps that name as it is when the text is parsed again.
///
/// The Windows forms without `\\?\` follow `GetFullPathNameW`. A name followed by a separator
/// loses one trailing dot when the character before that dot is not a dot: `C:\work.\app` is
/// `C:\work\app`, and `C:\work..\app` and `C:\work .\app` are not. When the text does not end
/// with a separator, the last name left after `.` and `..` are resolved loses all its trailing
/// dots and spaces, and is dropped if nothing is left: `C:\work\app. .` and `C:\work\app\...` are
/// `C:\work\app`. When no name is left, that applies to the share name. The server name and other
/// names keep their dots and spaces.
#[derive(Clone, Debug)]
pub struct AbsPath {
    style: PathStyle,
    prefix: Prefix,
    names: Vec<String>,
}

impl AbsPath {
    /// Parses an absolute path written in `style`.
    ///
    /// ```
    /// use craft_project_id::{AbsPath, PathStyle};
    ///
    /// let a = AbsPath::parse(r"C:\Work\App\.\src\..", PathStyle::Windows).unwrap();
    /// let b = AbsPath::parse("c:/work/app", PathStyle::Windows).unwrap();
    /// assert_eq!(a, b);
    /// assert_eq!(a.to_string(), r"C:\Work\App");
    /// ```
    pub fn parse(text: &str, style: PathStyle) -> Result<Self, PathError> {
        check_text(text)?;
        match style {
            PathStyle::Posix => {
                let rest = text.strip_prefix('/').ok_or(PathError::NotAbsolute)?;
                let mut path = Self { style, prefix: Prefix::Root, names: Vec::new() };
                path.push_names(rest.split('/'))?;
                Ok(path)
            }
            PathStyle::Windows => parse_windows(text),
        }
    }

    /// The style the path is written in.
    pub fn style(&self) -> PathStyle {
        self.style
    }

    /// The names after the drive, share or `/`, in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.names.iter().map(String::as_str)
    }

    /// The path of `self` relative to `root`, or `None` when `self` is not `root` or a path
    /// inside it, or when a name below `root` holds a `\`. In the Windows style it is also `None`
    /// when a name below `root` is one [`AbsPath::join`] refuses, such as `dir ` or `CON`.
    ///
    /// The names below `root` keep their letter case as `self` writes them.
    pub fn relative_to(&self, root: &AbsPath) -> Option<RelPath> {
        let depth = self.depth_under(root)?;
        let names = self.names.get(depth..)?;
        if names.iter().any(|n| n.contains('\\') || (self.style == PathStyle::Windows && !windows_name_ok(n))) {
            return None;
        }
        Some(RelPath { names: names.to_vec() })
    }

    /// Whether `self` is `root` or a path inside it.
    pub fn starts_with(&self, root: &AbsPath) -> bool {
        self.depth_under(root).is_some()
    }

    /// The number of names in `root`, when `self` is `root` or a path inside it.
    fn depth_under(&self, root: &AbsPath) -> Option<usize> {
        if self.style != root.style || !prefix_eq(self.style, &self.prefix, &root.prefix) || self.names.len() < root.names.len() {
            return None;
        }
        let same = root.names.iter().zip(&self.names).all(|(a, b)| name_eq(self.style, a, b));
        same.then_some(root.names.len())
    }

    /// `rel` resolved under `self`. In the Windows style every name of `rel` must be one a
    /// Windows path can hold. A result longer than [`MAX_PATH_BYTES`] when written out is
    /// refused.
    pub fn join(&self, rel: &RelPath) -> Result<AbsPath, PathError> {
        if self.style == PathStyle::Windows
            && let Some(bad) = rel.names.iter().find(|n| !windows_name_ok(n))
        {
            return Err(PathError::NotRepresentable(bad.clone()));
        }
        let mut path = self.clone();
        path.names.extend(rel.names.iter().cloned());
        path.within_length()
    }

    /// Whether `rel`, the names of `self` below `root`, joined to `root` is no longer than
    /// [`MAX_PATH_BYTES`] when written out. It is no longer than `self` when `root` spells its
    /// share and names in no more bytes than `self` spells them, and the join is only built when
    /// `root` spells them in more.
    fn rejoins_within_length(&self, root: &AbsPath, rel: &RelPath) -> bool {
        let depth = root.names.len();
        let spelled = |path: &AbsPath| {
            let prefix = match &path.prefix {
                Prefix::Share { server, share } => server.len() + share.len(),
                Prefix::Root | Prefix::Drive(_) => 0,
            };
            prefix + path.names.iter().take(depth).map(String::len).sum::<usize>()
        };
        spelled(root) <= spelled(self) || root.join(rel).is_ok()
    }

    /// `self`, when its written form is no longer than [`MAX_PATH_BYTES`], so that it parses
    /// again.
    fn within_length(self) -> Result<Self, PathError> {
        struct Count(usize);
        impl fmt::Write for Count {
            fn write_str(&mut self, s: &str) -> fmt::Result {
                self.0 += s.len();
                Ok(())
            }
        }
        let mut count = Count(0);
        fmt::write(&mut count, format_args!("{self}")).map_err(|_| PathError::TooLong)?;
        if count.0 > MAX_PATH_BYTES { Err(PathError::TooLong) } else { Ok(self) }
    }

    /// `text` resolved against `self` the way Git resolves the path in a `.git` file or a
    /// `commondir` file: an absolute path stands on its own, and any other path is relative to
    /// `self`. In the Windows style a path that starts with one separator starts at the drive or
    /// share of `self`, and a path such as `D:dir` is refused. A result longer than
    /// [`MAX_PATH_BYTES`] when written out is refused.
    ///
    /// Each `..` removes the name before it as text. The file system follows a link in that name
    /// first, so the result can name another directory when a name before a `..` is a link.
    /// [`git_dir_path`](crate::git_dir_path) and [`worktree_link`](crate::worktree_link) refuse such
    /// a path.
    pub fn resolve(&self, text: &str) -> Result<AbsPath, PathError> {
        check_text(text)?;
        match AbsPath::parse(text, self.style) {
            Ok(path) => return Ok(path),
            Err(PathError::NotAbsolute) => {}
            Err(e) => return Err(e),
        }
        let style = self.style;
        let mut path = self.clone();
        let mut rest = text;
        if style == PathStyle::Windows {
            if drive_prefix(text).is_some() {
                return Err(PathError::Unsupported);
            }
            // A share path without its share name, such as `\\server`.
            if text.len() >= 2 && text.chars().take(2).all(|c| style.is_separator(c)) {
                return Err(PathError::NotAbsolute);
            }
            if text.starts_with(|c| style.is_separator(c)) {
                path.names.clear();
                rest = text.trim_start_matches(|c| style.is_separator(c));
            }
        }
        path.push_names(rest.split(|c| style.is_separator(c)))?;
        path.within_length()
    }

    /// Appends names, skipping empty names and `.` and removing a name for each `..`. A `..` at
    /// the root stays at the root. In the Windows style, trailing dots and spaces are removed as
    /// the type's documentation describes.
    fn push_names<'a>(&mut self, parts: impl Iterator<Item = &'a str>) -> Result<(), PathError> {
        let windows = self.style == PathStyle::Windows;
        let mut parts = parts.peekable();
        let mut ends_in_name = false;
        while let Some(part) = parts.next() {
            let last = parts.peek().is_none();
            let part = if windows && !last { without_one_trailing_dot(part) } else { part };
            ends_in_name = last && !part.is_empty();
            match part {
                "" | "." => {}
                ".." => {
                    self.names.pop();
                }
                name => self.names.push(name.to_owned()),
            }
        }
        if windows && ends_in_name { self.trim_last_name() } else { Ok(()) }
    }

    /// Removes the trailing dots and spaces of the last name, or of the share name when there is
    /// no name, and drops a name that becomes empty.
    fn trim_last_name(&mut self) -> Result<(), PathError> {
        if let Some(name) = self.names.last_mut() {
            name.truncate(name.trim_end_matches(['.', ' ']).len());
            if name.is_empty() {
                self.names.pop();
            }
        } else if let Prefix::Share { share, .. } = &mut self.prefix {
            share.truncate(share.trim_end_matches(['.', ' ']).len());
            if share.is_empty() {
                return Err(PathError::NotAbsolute);
            }
        }
        Ok(())
    }
}

/// `name` without its trailing dot, when it ends with one dot after a character that is not a
/// dot. `.` and `..` are returned unchanged.
fn without_one_trailing_dot(name: &str) -> &str {
    match name.strip_suffix('.') {
        Some(stem) if !stem.is_empty() && !stem.ends_with('.') => stem,
        _ => name,
    }
}

/// A Windows absolute path: `C:\...`, `\\server\share\...`, or their `\\?\` forms.
fn parse_windows(text: &str) -> Result<AbsPath, PathError> {
    let style = PathStyle::Windows;
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        // In this form only `\` separates names.
        let (prefix, tail) = if let Some(unc) = strip_prefix_ignore_case(rest, r"UNC\") {
            let mut parts = unc.splitn(3, '\\');
            let server = parts.next().unwrap_or("");
            let share = parts.next().unwrap_or("");
            if [server, share].iter().any(|name| *name == "." || *name == ".." || !windows_name_ok(name)) {
                return Err(PathError::Unsupported);
            }
            (share_prefix(server, share)?, parts.next().unwrap_or(""))
        } else {
            // `\\?\C:` with nothing after it names the volume, not its root folder.
            let (prefix, tail) = drive_prefix(rest).ok_or(PathError::Unsupported)?;
            if !tail.starts_with('\\') {
                return Err(PathError::Unsupported);
            }
            (prefix, tail)
        };
        // Names that mean something else without the prefix (`.`, `..`, a trailing dot or space,
        // a device name, a `/`) are refused, since `Display` writes the path without it.
        if tail.split('\\').any(|name| !name.is_empty() && (name == "." || name == ".." || !windows_name_ok(name))) {
            return Err(PathError::Unsupported);
        }
        let mut path = AbsPath { style, prefix, names: Vec::new() };
        path.push_names(tail.split('\\'))?;
        return Ok(path);
    }
    let is_sep = |c: char| style.is_separator(c);
    let mut chars = text.chars();
    if chars.next().is_some_and(is_sep) && chars.next().is_some_and(is_sep) {
        let rest = text.get(2..).unwrap_or("");
        let mut parts = rest.splitn(3, is_sep);
        let server = parts.next().unwrap_or("");
        let share = parts.next().unwrap_or("");
        let mut path = AbsPath { style, prefix: share_prefix(server, share)?, names: Vec::new() };
        match parts.next() {
            Some(tail) => path.push_names(tail.split(is_sep))?,
            // The share name ends the text.
            None => path.trim_last_name()?,
        }
        return Ok(path);
    }
    match drive_prefix(text) {
        Some((prefix, tail)) if tail.starts_with(is_sep) => {
            let mut path = AbsPath { style, prefix, names: Vec::new() };
            path.push_names(tail.split(is_sep))?;
            Ok(path)
        }
        _ => Err(PathError::NotAbsolute),
    }
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| text.get(prefix.len()..)).flatten()
}

/// `X:` at the start of `text`, and the text after it.
fn drive_prefix(text: &str) -> Option<(Prefix, &str)> {
    let mut chars = text.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    (chars.next() == Some(':')).then(|| (Prefix::Drive(letter.to_ascii_uppercase()), text.get(2..).unwrap_or("")))
}

fn share_prefix(server: &str, share: &str) -> Result<Prefix, PathError> {
    if server.is_empty() || share.is_empty() {
        return Err(PathError::NotAbsolute);
    }
    // `\\.\` and `\\?\` written with other separators are device paths.
    if server == "." || server == "?" {
        return Err(PathError::Unsupported);
    }
    Ok(Prefix::Share { server: server.to_owned(), share: share.to_owned() })
}

/// The character Windows compares file names by: `c` mapped through the uppercase table that
/// `RtlUpcaseUnicodeChar` uses, which NTFS volumes formatted by current Windows also hold. A
/// letter whose uppercase does not lead back to it (`ı`, `ſ`, `ς`, `ǅ`, `µ`), a case pair the table
/// does not hold (`ɪ` and `Ɪ`), and every character outside the Basic Multilingual Plane is left as
/// it is.
fn fold(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_uppercase();
    }
    let Ok(unit) = u16::try_from(u32::from(c)) else {
        return c;
    };
    let index = UPCASE.partition_point(|&(first, ..)| first <= unit);
    let Some(&(first, last, stride, delta)) = index.checked_sub(1).and_then(|i| UPCASE.get(i)) else {
        return c;
    };
    if unit > last || (unit - first) % u16::from(stride) != 0 {
        return c;
    }
    char::from_u32(u32::from(unit).wrapping_add_signed(delta)).unwrap_or(c)
}

/// The uppercase table, as runs `(first, last, stride, delta)`: every `stride`th code unit from
/// `first` to `last` maps to itself plus `delta`. Code units in no run map to themselves.
const UPCASE: [(u16, u16, u8, i32); 134] = [
    (0x0061, 0x007A, 1, -32),
    (0x00E0, 0x00F6, 1, -32),
    (0x00F8, 0x00FE, 1, -32),
    (0x00FF, 0x00FF, 1, 121),
    (0x0101, 0x012F, 2, -1),
    (0x0133, 0x0137, 2, -1),
    (0x013A, 0x0148, 2, -1),
    (0x014B, 0x0177, 2, -1),
    (0x017A, 0x017E, 2, -1),
    (0x0180, 0x0180, 1, 195),
    (0x0183, 0x0185, 2, -1),
    (0x0188, 0x0188, 1, -1),
    (0x018C, 0x018C, 1, -1),
    (0x0192, 0x0192, 1, -1),
    (0x0195, 0x0195, 1, 97),
    (0x0199, 0x0199, 1, -1),
    (0x019A, 0x019A, 1, 163),
    (0x019E, 0x019E, 1, 130),
    (0x01A1, 0x01A5, 2, -1),
    (0x01A8, 0x01A8, 1, -1),
    (0x01AD, 0x01AD, 1, -1),
    (0x01B0, 0x01B0, 1, -1),
    (0x01B4, 0x01B6, 2, -1),
    (0x01B9, 0x01B9, 1, -1),
    (0x01BD, 0x01BD, 1, -1),
    (0x01BF, 0x01BF, 1, 56),
    (0x01C6, 0x01C6, 1, -2),
    (0x01C9, 0x01C9, 1, -2),
    (0x01CC, 0x01CC, 1, -2),
    (0x01CE, 0x01DC, 2, -1),
    (0x01DD, 0x01DD, 1, -79),
    (0x01DF, 0x01EF, 2, -1),
    (0x01F3, 0x01F3, 1, -2),
    (0x01F5, 0x01F5, 1, -1),
    (0x01F9, 0x021F, 2, -1),
    (0x0223, 0x0233, 2, -1),
    (0x023C, 0x023C, 1, -1),
    (0x0242, 0x0242, 1, -1),
    (0x0247, 0x024F, 2, -1),
    (0x0250, 0x0250, 1, 10783),
    (0x0251, 0x0251, 1, 10780),
    (0x0253, 0x0253, 1, -210),
    (0x0254, 0x0254, 1, -206),
    (0x0256, 0x0257, 1, -205),
    (0x0259, 0x0259, 1, -202),
    (0x025B, 0x025B, 1, -203),
    (0x0260, 0x0260, 1, -205),
    (0x0263, 0x0263, 1, -207),
    (0x0268, 0x0268, 1, -209),
    (0x0269, 0x0269, 1, -211),
    (0x026B, 0x026B, 1, 10743),
    (0x026F, 0x026F, 1, -211),
    (0x0271, 0x0271, 1, 10749),
    (0x0272, 0x0272, 1, -213),
    (0x0275, 0x0275, 1, -214),
    (0x027D, 0x027D, 1, 10727),
    (0x0280, 0x0280, 1, -218),
    (0x0283, 0x0283, 1, -218),
    (0x0288, 0x0288, 1, -218),
    (0x0289, 0x0289, 1, -69),
    (0x028A, 0x028B, 1, -217),
    (0x028C, 0x028C, 1, -71),
    (0x0292, 0x0292, 1, -219),
    (0x0371, 0x0373, 2, -1),
    (0x0377, 0x0377, 1, -1),
    (0x037B, 0x037D, 1, 130),
    (0x03AC, 0x03AC, 1, -38),
    (0x03AD, 0x03AF, 1, -37),
    (0x03B1, 0x03C1, 1, -32),
    (0x03C3, 0x03CB, 1, -32),
    (0x03CC, 0x03CC, 1, -64),
    (0x03CD, 0x03CE, 1, -63),
    (0x03D7, 0x03D7, 1, -8),
    (0x03D9, 0x03EF, 2, -1),
    (0x03F2, 0x03F2, 1, 7),
    (0x03F8, 0x03F8, 1, -1),
    (0x03FB, 0x03FB, 1, -1),
    (0x0430, 0x044F, 1, -32),
    (0x0450, 0x045F, 1, -80),
    (0x0461, 0x0481, 2, -1),
    (0x048B, 0x04BF, 2, -1),
    (0x04C2, 0x04CE, 2, -1),
    (0x04CF, 0x04CF, 1, -15),
    (0x04D1, 0x0523, 2, -1),
    (0x0561, 0x0586, 1, -48),
    (0x1D79, 0x1D79, 1, 35332),
    (0x1D7D, 0x1D7D, 1, 3814),
    (0x1E01, 0x1E95, 2, -1),
    (0x1EA1, 0x1EFF, 2, -1),
    (0x1F00, 0x1F07, 1, 8),
    (0x1F10, 0x1F15, 1, 8),
    (0x1F20, 0x1F27, 1, 8),
    (0x1F30, 0x1F37, 1, 8),
    (0x1F40, 0x1F45, 1, 8),
    (0x1F51, 0x1F57, 2, 8),
    (0x1F60, 0x1F67, 1, 8),
    (0x1F70, 0x1F71, 1, 74),
    (0x1F72, 0x1F75, 1, 86),
    (0x1F76, 0x1F77, 1, 100),
    (0x1F78, 0x1F79, 1, 128),
    (0x1F7A, 0x1F7B, 1, 112),
    (0x1F7C, 0x1F7D, 1, 126),
    (0x1F80, 0x1F87, 1, 8),
    (0x1F90, 0x1F97, 1, 8),
    (0x1FA0, 0x1FA7, 1, 8),
    (0x1FB0, 0x1FB1, 1, 8),
    (0x1FB3, 0x1FB3, 1, 9),
    (0x1FC3, 0x1FC3, 1, 9),
    (0x1FD0, 0x1FD1, 1, 8),
    (0x1FE0, 0x1FE1, 1, 8),
    (0x1FE5, 0x1FE5, 1, 7),
    (0x1FF3, 0x1FF3, 1, 9),
    (0x214E, 0x214E, 1, -28),
    (0x2170, 0x217F, 1, -16),
    (0x2184, 0x2184, 1, -1),
    (0x24D0, 0x24E9, 1, -26),
    (0x2C30, 0x2C5E, 1, -48),
    (0x2C61, 0x2C61, 1, -1),
    (0x2C65, 0x2C65, 1, -10795),
    (0x2C66, 0x2C66, 1, -10792),
    (0x2C68, 0x2C6C, 2, -1),
    (0x2C73, 0x2C73, 1, -1),
    (0x2C76, 0x2C76, 1, -1),
    (0x2C81, 0x2CE3, 2, -1),
    (0x2D00, 0x2D25, 1, -7264),
    (0xA641, 0xA65F, 2, -1),
    (0xA663, 0xA66D, 2, -1),
    (0xA681, 0xA697, 2, -1),
    (0xA723, 0xA72F, 2, -1),
    (0xA733, 0xA76F, 2, -1),
    (0xA77A, 0xA77C, 2, -1),
    (0xA77F, 0xA787, 2, -1),
    (0xA78C, 0xA78C, 1, -1),
    (0xFF41, 0xFF5A, 1, -32),
];

// `fold` searches the runs by their first code unit, so they are sorted and do not overlap.
const _: () = {
    let mut i = 1;
    while i < UPCASE.len() {
        assert!(UPCASE[i - 1].1 < UPCASE[i].0 && UPCASE[i].0 <= UPCASE[i].1 && UPCASE[i].2 > 0);
        i += 1;
    }
};

fn name_eq(style: PathStyle, a: &str, b: &str) -> bool {
    match style {
        PathStyle::Posix => a == b,
        PathStyle::Windows => a.chars().map(fold).eq(b.chars().map(fold)),
    }
}

fn hash_name<H: Hasher>(style: PathStyle, name: &str, state: &mut H) {
    match style {
        PathStyle::Posix => name.hash(state),
        PathStyle::Windows => {
            for c in name.chars() {
                fold(c).hash(state);
            }
            state.write_u8(0xff);
        }
    }
}

fn prefix_eq(style: PathStyle, a: &Prefix, b: &Prefix) -> bool {
    match (a, b) {
        (Prefix::Root, Prefix::Root) => true,
        (Prefix::Drive(x), Prefix::Drive(y)) => x == y,
        (Prefix::Share { server: s1, share: h1 }, Prefix::Share { server: s2, share: h2 }) => name_eq(style, s1, s2) && name_eq(style, h1, h2),
        _ => false,
    }
}

impl PartialEq for AbsPath {
    fn eq(&self, other: &Self) -> bool {
        self.style == other.style
            && prefix_eq(self.style, &self.prefix, &other.prefix)
            && self.names.len() == other.names.len()
            && self.names.iter().zip(&other.names).all(|(a, b)| name_eq(self.style, a, b))
    }
}

impl Eq for AbsPath {}

impl Hash for AbsPath {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.style.hash(state);
        match &self.prefix {
            Prefix::Root => state.write_u8(0),
            Prefix::Drive(d) => {
                state.write_u8(1);
                d.hash(state);
            }
            Prefix::Share { server, share } => {
                state.write_u8(2);
                hash_name(self.style, server, state);
                hash_name(self.style, share, state);
            }
        }
        state.write_usize(self.names.len());
        for name in &self.names {
            hash_name(self.style, name, state);
        }
    }
}

impl fmt::Display for AbsPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sep = match self.style {
            PathStyle::Posix => "/",
            PathStyle::Windows => "\\",
        };
        match &self.prefix {
            Prefix::Root => f.write_str("/")?,
            Prefix::Drive(d) => write!(f, "{d}:\\")?,
            Prefix::Share { server, share } => {
                write!(f, "\\\\{server}\\{share}")?;
                if !self.names.is_empty() {
                    f.write_str("\\")?;
                }
            }
        }
        for (i, name) in self.names.iter().enumerate() {
            if i > 0 {
                f.write_str(sep)?;
            }
            f.write_str(name)?;
        }
        // Without a separator after it, a last name that ends with a dot or a space would lose
        // them when the text is parsed again.
        let last = match (&self.prefix, self.names.last()) {
            (_, Some(name)) => Some(name.as_str()),
            (Prefix::Share { share, .. }, None) => Some(share.as_str()),
            _ => None,
        };
        if self.style == PathStyle::Windows && last.is_some_and(|name| name.ends_with(['.', ' '])) {
            f.write_str("\\")?;
        }
        Ok(())
    }
}

/// Whether a Windows path can hold `name`.
fn windows_name_ok(name: &str) -> bool {
    if name.chars().any(|c| matches!(c, '\0'..='\x1f' | '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\' | '/')) {
        return false;
    }
    if name.ends_with(['.', ' ']) {
        return false;
    }
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let numbered = ["COM", "LPT"].iter().any(|d| {
        let mut digits = strip_prefix_ignore_case(stem, d).unwrap_or("").chars();
        digits.next().is_some_and(|c| matches!(c, '1'..='9' | '¹' | '²' | '³')) && digits.next().is_none()
    });
    let device = numbered || ["CON", "PRN", "AUX", "NUL"].iter().any(|d| stem.eq_ignore_ascii_case(d));
    !device
}

/// A path relative to a folder, written with `/` separators and without `.`, `..` or empty
/// names. The folder itself is the path with no names, written `.`.
///
/// A `RelPath` is the form a path inside a project is stored in, so that it resolves under the
/// project's folder on any machine and in either [`PathStyle`].
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelPath {
    names: Vec<String>,
}

impl RelPath {
    /// Parses a relative path written with `/` separators. `.` names are dropped and each `..`
    /// removes the name before it.
    ///
    /// ```
    /// use craft_project_id::RelPath;
    ///
    /// let p = RelPath::parse("docs/./notes/../guide.md").unwrap();
    /// assert_eq!(p.to_string(), "docs/guide.md");
    /// assert!(RelPath::parse("../outside").is_err());
    /// ```
    pub fn parse(text: &str) -> Result<Self, PathError> {
        check_text(text)?;
        if text.contains('\\') {
            return Err(PathError::Backslash);
        }
        if text.starts_with('/') {
            return Err(PathError::Absolute);
        }
        let mut names: Vec<String> = Vec::new();
        for part in text.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    if names.pop().is_none() {
                        return Err(PathError::Escapes);
                    }
                }
                name => names.push(name.to_owned()),
            }
        }
        Ok(Self { names })
    }

    /// Whether the path is the folder itself.
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// The names, in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.names.iter().map(String::as_str)
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.names.is_empty() {
            return f.write_str(".");
        }
        f.write_str(&self.names.join("/"))
    }
}

/// A path as it is stored in a record that other machines read: relative to the project root
/// when it is inside the project, and otherwise as written, marked as specific to the machine
/// that wrote it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoredPath {
    /// A path inside the project, relative to its root.
    InProject(RelPath),
    /// A path outside the project, in the text and style of the machine that recorded it.
    MachineSpecific(String),
}

impl StoredPath {
    /// The stored form of `path` for a project whose root on this machine is `root`.
    /// A path that [`AbsPath::relative_to`] cannot write relative to `root`, such as
    /// `C:\work\app\dir \file` under `C:\work\app`, is stored as machine specific. So is a path
    /// whose relative form, joined to `root`, is longer than [`MAX_PATH_BYTES`]: in the Windows
    /// style `root` can spell its names with more bytes than `path` does (`ⱥ` against `Ⱥ`).
    ///
    /// Windows paths compare without letter case, so for the root `C:\src\app` the path
    /// `C:\src\APP\a.txt` is inside the project. In a case-sensitive Windows folder `app` and `APP`
    /// can be two folders, and the caller has to tell them apart before the call.
    pub fn record(root: &AbsPath, path: &AbsPath) -> Self {
        match path.relative_to(root) {
            Some(rel) if path.rejoins_within_length(root, &rel) => Self::InProject(rel),
            _ => Self::MachineSpecific(path.to_string()),
        }
    }

    /// The path on a machine where the project's root is `root`. A machine-specific path is
    /// parsed in `root`'s style, so one written on a machine of the other style is refused.
    pub fn resolve(&self, root: &AbsPath) -> Result<AbsPath, PathError> {
        match self {
            Self::InProject(rel) => root.join(rel),
            // The Windows parser reads the POSIX path `/\srv\share` as a share. No recorded Windows
            // path starts with `/`.
            Self::MachineSpecific(text) if root.style() == PathStyle::Windows && text.starts_with('/') => Err(PathError::NotAbsolute),
            Self::MachineSpecific(text) => AbsPath::parse(text, root.style()),
        }
    }
}
