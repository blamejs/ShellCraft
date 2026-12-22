//! Character sets of [RFC 6749 Appendix A](https://www.rfc-editor.org/rfc/rfc6749#appendix-A).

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
