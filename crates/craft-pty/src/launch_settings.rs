//! The helper's bounded environment settings stream.

use std::ffi::OsStr;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::process::Command;

pub(crate) fn apply_environment(command: &mut Command, mut input: impl Read) -> io::Result<()> {
    // Bound launch setup while allowing environment sizes well above the usual exec limits.
    let mut remaining = 8 * 1024 * 1024usize;
    let mut length = [0; 4];
    let mut record = Vec::new();
    loop {
        input.read_exact(&mut length)?;
        let key_length = u32::from_ne_bytes(length);
        if key_length == u32::MAX {
            return Ok(());
        }
        remaining = remaining.checked_sub(2 * length.len()).ok_or_else(settings_too_large)?;
        record.clear();
        read_value(&mut input, key_length, &mut remaining, &mut record)?;
        let key_end = record.len();
        input.read_exact(&mut length)?;
        match u32::from_ne_bytes(length) {
            u32::MAX => command.env_remove(OsStr::from_bytes(&record)),
            len => {
                read_value(&mut input, len, &mut remaining, &mut record)?;
                let (key, value) = record.split_at(key_end);
                command.env(OsStr::from_bytes(key), OsStr::from_bytes(value))
            }
        };
    }
}

fn read_value(input: &mut impl Read, len: u32, remaining: &mut usize, record: &mut Vec<u8>) -> io::Result<()> {
    *remaining = remaining.checked_sub(len as usize).ok_or_else(settings_too_large)?;
    if input.take(u64::from(len)).read_to_end(record)? != len as usize {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

fn settings_too_large() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "the terminal environment is too large")
}
