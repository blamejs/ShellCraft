//! Character sets of [RFC 6749 Appendix A](https://www.rfc-editor.org/rfc/rfc6749#appendix-A) and
//! of URLs.

/// `VSCHAR`, the characters of codes, tokens, `state` and client ids: `%x20-7E`.
pub(crate) fn is_vschar(byte: u8) -> bool {
    (0x20..=0x7e).contains(&byte)
}

/// `NQCHAR`, the characters of a scope token: `%x21 / %x23-5B / %x5D-7E`.
pub(crate) fn is_nqchar(byte: u8) -> bool {
    byte == 0x21 || (0x23..=0x5b).contains(&byte) || (0x5d..=0x7e).contains(&byte)
}

/// `NQSCHAR`, the characters of an `error` code: `%x20-21 / %x23-5B / %x5D-7E`.
pub(crate) fn is_nqschar(byte: u8) -> bool {
    byte == 0x20 || is_nqchar(byte)
}

/// One or more characters, all in the set, and no more than `max` bytes.
pub(crate) fn all_in(value: &str, max: usize, set: fn(u8) -> bool) -> bool {
    !value.is_empty() && value.len() <= max && value.bytes().all(set)
}

/// Whether what follows a URL's authority holds only the characters of a path and query, with two
/// hex digits after each `%`
/// ([RFC 3986 sections 3.3 and 3.4](https://www.rfc-editor.org/rfc/rfc3986#section-3.3)). A `#` is
/// not one of them, so a fragment is refused.
pub(crate) fn is_path_and_query(text: &str) -> bool {
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        let usable = match byte {
            b'%' => (0..2).all(|_| bytes.next().is_some_and(|digit| digit.is_ascii_hexdigit())),
            _ => byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/?".contains(&byte),
        };
        if !usable {
            return false;
        }
    }
    true
}
