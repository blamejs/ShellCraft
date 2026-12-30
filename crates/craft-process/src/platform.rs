//! The process group (Unix) or Job Object (Windows) that holds a program and everything it starts.

use std::process::ChildStdin;

use crate::output_pipe::Pipe;

pub(crate) use imp::{Child, Group, launch};

#[cfg(windows)]
mod windows_native;

pub(crate) struct Pipes {
    pub(crate) stdin: Option<ChildStdin>,
    pub(crate) stdout: Option<Pipe>,
    pub(crate) stderr: Option<Pipe>,
}

#[cfg(not(windows))]
impl Pipes {
    fn take(child: &mut std::process::Child) -> Self {
        #[cfg(unix)]
        let (stdout, stderr) = {
            use std::fs::File;
            use std::os::fd::OwnedFd;
            (child.stdout.take().map(|pipe| File::from(OwnedFd::from(pipe))), child.stderr.take().map(|pipe| File::from(OwnedFd::from(pipe))))
        };
        #[cfg(not(unix))]
        let (stdout, stderr) = (child.stdout.take().map(|pipe| Box::new(pipe) as Pipe), child.stderr.take().map(|pipe| Box::new(pipe) as Pipe));
        Self { stdin: child.stdin.take(), stdout, stderr }
    }
}

#[cfg(unix)]
mod imp {
    use std::io;
    use std::os::unix::process::CommandExt;
    pub(crate) use std::process::Child;
    use std::process::Command;

    use rustix::io::Errno;
    use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};

    use super::Pipes;

    /// The program leads a new process group, whose id is its process id.
    pub(crate) fn prepare(cmd: &mut Command) {
        cmd.process_group(0);
    }

    pub(crate) fn launch(mut cmd: Command) -> io::Result<(Child, Group, Pipes)> {
        prepare(&mut cmd);
        let mut child = cmd.spawn()?;
        let group = Group::new(&child);
        let pipes = Pipes::take(&mut child);
        Ok((child, group, pipes))
    }

    /// The program's process group.
    #[derive(Debug)]
    pub(crate) struct Group {
        id: Option<Pid>,
    }

    impl Group {
        pub(crate) fn new(child: &Child) -> Self {
            Group { id: i32::try_from(child.id()).ok().and_then(Pid::from_raw) }
        }

        /// Reports whether the program has exited without reaping it.
        pub(crate) fn has_exited(&mut self, _child: &mut Child) -> io::Result<bool> {
            let id = self.id.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid child process id"))?;
            loop {
                match waitid(WaitId::Pid(id), WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT) {
                    Ok(status) => return Ok(status.is_some()),
                    Err(Errno::INTR) => continue,
                    Err(Errno::CHILD) => {
                        self.id = None;
                        return Err(Errno::CHILD.into());
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }

        /// Sends SIGKILL to every process in the group, the program included. The leader is
        /// reaped only after the signal, so its process id keeps the group id reserved until then.
        pub(crate) fn kill(&mut self, child: &mut Child) {
            if self.has_exited(child).is_err() {
                return;
            }
            if let Some(id) = self.id {
                // ESRCH: the group is already empty.
                let _ = kill_process_group(id, Signal::KILL);
            }
            let _ = child.kill();
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::io;
    use std::process::{Command, Stdio};

    use process_wrap::std::{ChildWrapper, CommandWrap, CreationFlags, JobObject, KillOnDrop};

    use crate::output_pipe;

    use super::Pipes;

    pub(crate) type Child = Box<dyn ChildWrapper>;

    /// `CREATE_NO_WINDOW`: a console program started from a windowed app gets no console window;
    /// its output is piped, so it never needs one.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    pub(crate) fn launch(mut cmd: Command, env_clear: bool, piped_stdin: bool) -> io::Result<(Child, Group, Pipes)> {
        let (stdout, child_stdout) = output_pipe::pair()?;
        let (stderr, child_stderr) = output_pipe::pair()?;
        let mut child = if super::windows_native::can_launch(&cmd) {
            super::windows_native::launch(&cmd, env_clear, piped_stdin, child_stdout, child_stderr)?
        } else {
            cmd.stdout(Stdio::from(child_stdout)).stderr(Stdio::from(child_stderr));
            let mut command = CommandWrap::from(cmd);
            command.wrap(CreationFlags(CREATE_NO_WINDOW)).wrap(KillOnDrop).wrap(JobObject);
            command.spawn()?
        };
        let pipes = Pipes { stdin: child.stdin().take(), stdout: Some(stdout), stderr: Some(stderr) };
        Ok((child, Group, pipes))
    }

    /// On Windows the child wrapper owns the job, which it attaches before resuming the process.
    #[derive(Debug)]
    pub(crate) struct Group;

    impl Group {
        /// Observe the leader so a process that exits with a live descendant can be finished.
        pub(crate) fn has_exited(&self, child: &mut Child) -> io::Result<bool> {
            // JobObject is the outermost wrapper. Its own wait observes every job member.
            child.inner_mut().try_wait().map(|status| status.is_some())
        }

        /// Requests termination of every process in the job without waiting for them to exit.
        pub(crate) fn kill(&mut self, child: &mut Child) {
            let _ = child.start_kill();
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use std::io;
    pub(crate) use std::process::Child;
    use std::process::Command;

    use super::Pipes;

    pub(crate) fn launch(mut cmd: Command) -> io::Result<(Child, Group, Pipes)> {
        let mut child = cmd.spawn()?;
        let pipes = Pipes::take(&mut child);
        Ok((child, Group, pipes))
    }

    /// No group: only the program itself is stopped.
    #[derive(Debug)]
    pub(crate) struct Group;

    impl Group {
        /// Reports whether the program has exited.
        pub(crate) fn has_exited(&self, child: &mut Child) -> io::Result<bool> {
            child.try_wait().map(|status| status.is_some())
        }

        pub(crate) fn kill(&mut self, child: &mut Child) {
            let _ = child.kill();
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::io;
    use std::process::Command;

    use rustix::process::{Pid, WaitId, WaitIdOptions, test_kill_process, waitid};

    use super::imp::{Group, prepare};

    #[test]
    fn a_reaped_leader_no_longer_authorizes_group_signals() {
        let mut command = Command::new("sh");
        command.args(["-c", "exit 0"]);
        prepare(&mut command);
        let mut child = command.spawn().unwrap();
        let mut group = Group::new(&child);
        assert!(child.wait().unwrap().success());
        let error = group.has_exited(&mut child).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(rustix::io::Errno::CHILD.raw_os_error()));
        assert_eq!(group.has_exited(&mut child).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn observing_exit_keeps_the_leader_until_reaped() {
        let mut cmd = Command::new("true");
        prepare(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        let mut group = Group::new(&child);
        let id = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        // Blocks until the program has exited, without reaping it.
        waitid(WaitId::Pid(id), WaitIdOptions::EXITED | WaitIdOptions::NOWAIT).unwrap();
        assert!(group.has_exited(&mut child).unwrap());
        // `has_exited` did not reap it: the process is still there to signal.
        assert!(test_kill_process(id).is_ok());
        assert!(child.try_wait().unwrap().unwrap().success());
    }
}
