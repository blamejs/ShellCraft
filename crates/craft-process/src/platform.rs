//! The process group (Unix) or Job Object (Windows) that holds a program and everything it starts.

pub(crate) use imp::{Group, prepare};

#[cfg(unix)]
mod imp {
    use std::io;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};

    use rustix::io::Errno;
    use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};

    /// The program leads a new process group, whose id is its process id.
    pub(crate) fn prepare(cmd: &mut Command) {
        cmd.process_group(0);
    }

    /// The program's process group.
    #[derive(Debug)]
    pub(crate) struct Group {
        id: Option<Pid>,
    }

    impl Group {
        pub(crate) fn new(child: &mut Child) -> io::Result<Self> {
            Ok(Group { id: i32::try_from(child.id()).ok().and_then(Pid::from_raw) })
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
    use std::os::windows::io::{AsHandle, AsRawHandle};
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command};

    use process_wrap::std::resume_process;
    use win32job::{ExtendedLimitInfo, Job};

    /// `CREATE_NO_WINDOW`: a console program started from a windowed app gets no console window;
    /// its output is piped, so it never needs one.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_SUSPENDED: u32 = 0x0000_0004;

    pub(crate) fn prepare(cmd: &mut Command) {
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
    }

    /// A Job Object that owns the process before its first instruction and kills every process
    /// in the job when its handle closes.
    #[derive(Debug)]
    pub(crate) struct Group {
        job: Option<Job>,
    }

    impl Group {
        pub(crate) fn new(child: &mut Child) -> io::Result<Self> {
            let mut info = ExtendedLimitInfo::new();
            info.limit_kill_on_job_close();
            let job = Job::create_with_limit_info(&info).map_err(io::Error::other)?;
            match job.assign_process(child.as_raw_handle() as isize) {
                Ok(()) => {
                    resume_process(child.as_handle())?;
                    Ok(Group { job: Some(job) })
                }
                // A program that has already exited cannot join a job; the run goes on without one,
                // and its exit status and output are still collected.
                Err(_) if matches!(child.try_wait(), Ok(Some(_))) => Ok(Group { job: None }),
                Err(e) => Err(io::Error::other(e)),
            }
        }

        /// Reports whether the program has exited.
        pub(crate) fn has_exited(&self, child: &mut Child) -> io::Result<bool> {
            child.try_wait().map(|status| status.is_some())
        }

        /// Ends the program, then closes the job, which ends every other process in it.
        pub(crate) fn kill(&mut self, child: &mut Child) {
            let _ = child.kill();
            drop(self.job.take());
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use std::io;
    use std::process::{Child, Command};

    pub(crate) fn prepare(_cmd: &mut Command) {}

    /// No group: only the program itself is stopped.
    #[derive(Debug)]
    pub(crate) struct Group;

    impl Group {
        pub(crate) fn new(_child: &mut Child) -> io::Result<Self> {
            Ok(Group)
        }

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
    use std::process::Command;

    use rustix::process::{Pid, WaitId, WaitIdOptions, test_kill_process, waitid};

    use super::{Group, prepare};

    #[test]
    fn a_reaped_leader_no_longer_authorizes_group_signals() {
        let mut command = Command::new("sh");
        command.args(["-c", "exit 0"]);
        prepare(&mut command);
        let mut child = command.spawn().unwrap();
        let mut group = Group::new(&mut child).unwrap();
        assert!(child.wait().unwrap().success());
        let error = group.has_exited(&mut child).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(rustix::io::Errno::CHILD.raw_os_error()));
        assert!(group.id.is_none());
    }

    #[test]
    fn observing_exit_keeps_the_leader_until_reaped() {
        let mut cmd = Command::new("true");
        prepare(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        let mut group = Group::new(&mut child).unwrap();
        let id = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        // Blocks until the program has exited, without reaping it.
        waitid(WaitId::Pid(id), WaitIdOptions::EXITED | WaitIdOptions::NOWAIT).unwrap();
        assert!(group.has_exited(&mut child).unwrap());
        // `has_exited` did not reap it: the process is still there to signal.
        assert!(test_kill_process(id).is_ok());
        assert!(child.try_wait().unwrap().unwrap().success());
    }
}
