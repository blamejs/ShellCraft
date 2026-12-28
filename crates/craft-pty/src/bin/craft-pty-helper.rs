//! Starts the requested program as the session leader of the inherited terminal.

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"))]
#[path = "../launch_settings.rs"]
mod launch_settings;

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
    launch_settings::apply_environment(&mut command, io::stdin().lock())?;
    let terminal = io::stderr();
    rustix::process::setsid()?;
    rustix::process::ioctl_tiocsctty(&terminal)?;
    rustix::stdio::dup2_stdin(&terminal)?;
    rustix::stdio::dup2_stdout(&terminal)?;
    Ok(command)
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd")))]
fn main() -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "the terminal helper is not supported on this platform"))
}
