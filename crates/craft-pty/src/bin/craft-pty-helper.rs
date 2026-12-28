//! Starts the requested program as the session leader of the inherited terminal.

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"))]
fn main() -> std::io::Result<()> {
    use std::fs::File;
    use std::io::{self, Write};
    use std::os::unix::process::CommandExt;

    // Preserve the launch pipe while redirecting the program's stdout to its terminal. The
    // pipe closes automatically on exec, so the parent can distinguish success from an error.
    let stdout = io::stdout();
    let pipe = match rustix::io::fcntl_dupfd_cloexec(&stdout, 3) {
        Ok(pipe) => pipe,
        Err(error) => return report_error(stdout.lock(), error.into()),
    };
    let mut pipe = File::from(pipe);
    let mut command = match prepare() {
        Ok(command) => command,
        Err(error) => return report_error(pipe, error),
    };
    pipe.write_all(&0i32.to_ne_bytes())?;
    report_error(pipe, command.exec())
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"))]
fn report_error(mut pipe: impl std::io::Write, error: std::io::Error) -> std::io::Result<()> {
    let code = error.raw_os_error().unwrap_or(rustix::io::Errno::INVAL.raw_os_error());
    pipe.write_all(&code.to_ne_bytes())?;
    pipe.flush()?;
    Err(error)
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"))]
fn prepare() -> std::io::Result<std::process::Command> {
    use std::io;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    let mut args = std::env::args_os().skip(1);
    let program = args.next().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing terminal program"))?;
    let argv0 = args.next().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing terminal program name"))?;
    let mut command = Command::new(program);
    command.arg0(argv0).args(args);
    apply_environment(&mut command, io::stdin().lock())?;
    let terminal = io::stderr();
    rustix::process::setsid()?;
    rustix::process::ioctl_tiocsctty(&terminal)?;
    rustix::stdio::dup2_stdin(&terminal)?;
    rustix::stdio::dup2_stdout(&terminal)?;
    Ok(command)
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"))]
fn apply_environment(command: &mut std::process::Command, mut input: impl std::io::Read) -> std::io::Result<()> {
    use std::ffi::OsString;
    use std::io;
    use std::os::unix::ffi::OsStringExt;

    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "the terminal environment is too large");
    // Bound launch setup while allowing environment sizes well above the usual exec limits.
    let mut remaining = 8 * 1024 * 1024usize;
    let mut length = [0; 4];
    loop {
        input.read_exact(&mut length)?;
        let key_length = u32::from_ne_bytes(length);
        if key_length == u32::MAX {
            return Ok(());
        }
        remaining = remaining.checked_sub(2 * length.len()).ok_or_else(invalid)?;
        let key = OsString::from_vec(read_value(&mut input, key_length, &mut remaining)?);
        input.read_exact(&mut length)?;
        match u32::from_ne_bytes(length) {
            u32::MAX => command.env_remove(key),
            len => command.env(key, OsString::from_vec(read_value(&mut input, len, &mut remaining)?)),
        };
    }
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"))]
fn read_value(input: &mut impl std::io::Read, len: u32, remaining: &mut usize) -> std::io::Result<Vec<u8>> {
    use std::io;

    let len = len as usize;
    *remaining = remaining.checked_sub(len).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the terminal environment is too large"))?;
    let mut value = vec![0; len];
    input.read_exact(&mut value)?;
    Ok(value)
}

#[cfg(all(test, any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd")))]
#[test]
fn an_incomplete_settings_transfer_is_rejected() {
    let mut command = std::process::Command::new("terminal-program");
    let mut message = Vec::new();
    message.extend_from_slice(&3u32.to_ne_bytes());
    message.extend_from_slice(b"KEY");
    message.extend_from_slice(&u32::MAX.to_ne_bytes());
    assert_eq!(apply_environment(&mut command, message.as_slice()).unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
    message.extend_from_slice(&u32::MAX.to_ne_bytes());
    apply_environment(&mut command, message.as_slice()).unwrap();
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd")))]
fn main() -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "the terminal helper is not supported on this platform"))
}
