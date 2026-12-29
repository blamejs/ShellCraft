//! Launch an explicitly named native executable without enumerating the system's threads.

use std::any::Any;
use std::fs::File;
use std::io;
use std::os::windows::io::{AsHandle, BorrowedHandle, OwnedHandle};
use std::path::{Component, Path, Prefix};
use std::process::{ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus};
use std::sync::OnceLock;

use process_wrap::std::{ChildWrapper, CommandWrap, CommandWrapper, CreationFlags, JobObject, KillOnDrop};
use windows_spawn::{CreationFlags as NativeFlags, SpawnOptions, Stdio, SuspendedChild};

use crate::output_pipe;
use crate::process::REAP_GRACE;

/// `windows-spawn` supports Windows 10 version 1809 and later.
const NATIVE_LAUNCH_MIN_BUILD: u32 = 17_763;
const CREATE_SUSPENDED: u32 = 0x0000_0004;

fn supports_native_launch(build: Option<u32>) -> bool {
    build.is_some_and(|build| build >= NATIVE_LAUNCH_MIN_BUILD)
}

fn windows_build() -> Option<u32> {
    windows_registry::LOCAL_MACHINE.open(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion").ok()?.get_string("CurrentBuildNumber").ok()?.parse().ok()
}

fn absolute_executable(path: &Path) -> bool {
    let Some(Component::Prefix(prefix)) = path.components().next() else { return false };
    matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        && path.is_absolute()
        && path.extension().is_some_and(|suffix| suffix.eq_ignore_ascii_case("exe"))
}

pub(super) fn can_launch(command: &Command) -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    absolute_executable(Path::new(command.get_program()))
        && command.get_envs().all(|(key, _)| !key.is_empty() && !key.as_encoded_bytes().contains(&b'='))
        && *SUPPORTED.get_or_init(|| supports_native_launch(windows_build()))
}

pub(super) fn launch(command: &Command, env_clear: bool, piped_stdin: bool, stdout: File, stderr: File) -> io::Result<Box<dyn ChildWrapper>> {
    let mut native = windows_spawn::Command::new(command.get_program());
    native.args(command.get_args());
    if env_clear {
        native.env_clear();
    }
    for (key, value) in command.get_envs() {
        if let Some(value) = value {
            native.env(key, value);
        } else {
            native.env_remove(key);
        }
    }
    if let Some(dir) = command.get_current_dir() {
        native.current_dir(dir);
    }
    let stdin = if piped_stdin {
        let (parent_stdin, child_stdin) = output_pipe::stdin_pair()?;
        native.stdin(child_stdin);
        Some(parent_stdin)
    } else {
        native.stdin(Stdio::null());
        None
    };
    native.stdout(stdout).stderr(stderr);
    let suspended = native.spawn_suspended_with(SpawnOptions::new().creation_flags(NativeFlags::NO_WINDOW))?;
    let pid = suspended.id();
    let mut options = CommandWrap::from(Command::new(command.get_program()));
    // The existing Job wrapper attaches and observes the complete tree. The explicit flag leaves
    // the primary thread suspended so this backend can resume it through its owned handle.
    options.wrap(CreationFlags(CREATE_SUSPENDED)).wrap(KillOnDrop);
    let mut child = JobObject
        .wrap_child(Box::new(NativeChild { suspended: Some(suspended), running: None, pid, stdin, stdout: None, stderr: None }), &options)?;
    let native =
        (child.inner_mut() as &mut dyn Any).downcast_mut::<NativeChild>().ok_or_else(|| io::Error::other("native child adapter unavailable"))?;
    native.resume()?;
    Ok(child)
}

#[derive(Debug)]
struct NativeChild {
    suspended: Option<SuspendedChild>,
    running: Option<windows_spawn::Child>,
    pid: u32,
    stdin: Option<ChildStdin>,
    // The capture readers already own the output pipes.
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
}

impl NativeChild {
    fn resume(&mut self) -> io::Result<()> {
        let child = self.suspended.take().ok_or_else(|| io::Error::other("native child already resumed"))?;
        let process = child.as_handle().try_clone_to_owned()?;
        match child.resume() {
            Ok(child) => {
                self.running = Some(child);
                Ok(())
            }
            Err(error) => {
                // The failed resume terminates the suspended child. Its duplicate remains waitable.
                let _ = wait_for_termination(&process);
                Err(error)
            }
        }
    }
}

impl ChildWrapper for NativeChild {
    fn inner(&self) -> &dyn ChildWrapper {
        self
    }

    fn inner_mut(&mut self) -> &mut dyn ChildWrapper {
        self
    }

    fn into_inner(self: Box<Self>) -> Box<dyn ChildWrapper> {
        self
    }

    fn process_handle(&self) -> Option<BorrowedHandle<'_>> {
        self.suspended.as_ref().map(AsHandle::as_handle).or_else(|| self.running.as_ref().map(AsHandle::as_handle))
    }

    fn stdin(&mut self) -> &mut Option<ChildStdin> {
        &mut self.stdin
    }

    fn stdout(&mut self) -> &mut Option<ChildStdout> {
        &mut self.stdout
    }

    fn stderr(&mut self) -> &mut Option<ChildStderr> {
        &mut self.stderr
    }

    fn id(&self) -> u32 {
        self.pid
    }

    fn start_kill(&mut self) -> io::Result<()> {
        if let Some(child) = self.suspended.take() {
            let process = child.as_handle().try_clone_to_owned();
            drop(child);
            wait_for_termination(&process?)?;
        }
        self.running.as_mut().map_or(Ok(()), windows_spawn::Child::kill)
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.running.as_mut().map_or(Ok(None), windows_spawn::Child::try_wait)
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        self.running.as_mut().ok_or_else(|| io::Error::other("native child was never resumed"))?.wait()
    }
}

fn wait_for_termination(process: &OwnedHandle) -> io::Result<()> {
    if child_tree_windows::wait_exit(process, REAP_GRACE)? {
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::TimedOut, "suspended child did not exit"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_launch_requires_a_supported_build_and_an_explicit_native_path() {
        assert!(supports_native_launch(Some(NATIVE_LAUNCH_MIN_BUILD)));
        assert!(!supports_native_launch(Some(NATIVE_LAUNCH_MIN_BUILD - 1)));
        assert!(!supports_native_launch(None));
        assert!(absolute_executable(Path::new(r"C:\Windows\System32\PING.EXE")));
        for path in [
            r"C:relative.exe",
            r"bin\tool.exe",
            "cmd.exe",
            r"C:\Scripts\installer.cmd",
            r"\\server\share\tool.exe",
            r"\\.\C:\Windows\System32\PING.EXE",
        ] {
            assert!(!absolute_executable(Path::new(path)), "{path}");
        }
    }
}
