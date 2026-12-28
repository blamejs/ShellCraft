//! The helper's bounded environment settings stream.

use std::ffi::OsString;
use std::io::{self, Read};
use std::os::unix::ffi::OsStringExt;
use std::process::Command;

pub(crate) fn apply_environment(command: &mut Command, mut input: impl Read) -> io::Result<()> {
    // Bound launch setup while allowing environment sizes well above the usual exec limits.
    let mut remaining = 8 * 1024 * 1024usize;
    let mut length = [0; 4];
    loop {
        input.read_exact(&mut length)?;
        let key_length = u32::from_ne_bytes(length);
        if key_length == u32::MAX {
            return Ok(());
        }
        remaining = remaining.checked_sub(2 * length.len()).ok_or_else(settings_too_large)?;
        let key = read_value(&mut input, key_length, &mut remaining)?;
        input.read_exact(&mut length)?;
        match u32::from_ne_bytes(length) {
            u32::MAX => command.env_remove(key),
            len => command.env(key, read_value(&mut input, len, &mut remaining)?),
        };
    }
}

fn read_value(input: &mut impl Read, len: u32, remaining: &mut usize) -> io::Result<OsString> {
    *remaining = remaining.checked_sub(len as usize).ok_or_else(settings_too_large)?;
    let mut value = Vec::new();
    input.take(u64::from(len)).read_to_end(&mut value)?;
    if value.len() != len as usize {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(OsString::from_vec(value))
}

fn settings_too_large() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "the terminal environment is too large")
}
