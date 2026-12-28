use std::ffi::OsStr;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::time::{Duration, Instant};

use craft_pty::{FALLBACK_SHELL, Pty, PtyLoop, PtySize, Spawn};
use rustix::fs::OFlags;
use rustix::io::FdFlags;
use rustix::process::{Pid, test_kill_process};

use crate::support::{contains, helper, read_to_close, read_until, sh, start};

#[test]
fn a_failed_launch_is_returned_by_spawn() {
    let invalid = Spawn::new(FALLBACK_SHELL).spawn(Path::new("craft-pty-helper")).err().unwrap();
    assert_eq!(invalid.kind(), io::ErrorKind::InvalidInput);
    let missing = Spawn::new("/dev/null/not-a-program").spawn(helper()).err().unwrap();
    assert_eq!(missing.kind(), io::ErrorKind::NotADirectory);
    let other = Spawn::new("/dev/null").spawn(Path::new(FALLBACK_SHELL)).err().unwrap();
    assert_eq!(other.kind(), io::ErrorKind::UnexpectedEof);
}

#[test]
fn a_login_shell_gets_a_dash_before_its_name() {
    assert_eq!(Spawn::new("/bin/zsh").login(true).argv0(), OsStr::new("-zsh"));
    assert_eq!(Spawn::new("/bin/zsh").argv0(), OsStr::new("/bin/zsh"));
    let (mut lp, mut child) = start(Spawn::new(FALLBACK_SHELL).login(true).arg("-c").arg("echo \"argv0=$0.\""));
    let out = read_to_close(&mut lp);
    assert!(contains(&out, b"argv0=-sh."), "{}", String::from_utf8_lossy(&out));
    assert!(child.wait().unwrap().success());
}

#[test]
fn the_program_leads_a_new_session_with_the_pty_as_its_controlling_terminal() {
    // Opening /dev/tty fails for a process that has no controlling terminal.
    let (mut lp, mut child) = sh("exec 3</dev/tty && echo ctty-ok; read x");
    let out = read_until(&mut lp, b"ctty-ok");
    assert!(contains(&out, b"ctty-ok"), "{}", String::from_utf8_lossy(&out));
    let pid = Pid::from_raw(child.pid() as i32).unwrap();
    assert_eq!(rustix::process::getsid(Some(pid)).unwrap(), pid);
    assert_eq!(rustix::process::getpgid(Some(pid)).unwrap(), pid);
    lp.input().try_push(b"\n").unwrap();
    read_to_close(&mut lp);
    assert!(child.wait().unwrap().success());
}

#[test]
fn ctrl_c_interrupts_the_foreground_program() {
    let (mut lp, mut child) = sh("echo ready; exec sleep 600");
    read_until(&mut lp, b"ready");
    lp.input().try_push(&[0x03]).unwrap();
    read_to_close(&mut lp);
    assert_eq!(child.wait().unwrap().signal(), Some(rustix::process::Signal::INT.as_raw()));
}

#[test]
fn the_environment_folder_and_size_reach_the_program() {
    let spawn = Spawn::new(FALLBACK_SHELL)
        .arg("-c")
        .arg("echo \"v=$CRAFT_PTY_TEST.\"; echo \"gone=${HOME-unset}.\"; pwd; stty size")
        .env("CRAFT_PTY_TEST", "on")
        .env_remove("HOME")
        .current_dir("/")
        .size(PtySize::cells(33, 101));
    let (mut lp, mut child) = start(spawn);
    let out = String::from_utf8_lossy(&read_to_close(&mut lp)).replace('\r', "");
    assert!(out.contains("v=on."), "{out}");
    assert!(out.contains("gone=unset."), "{out}");
    assert!(out.lines().any(|l| l == "/"), "{out}");
    assert!(out.contains("33 101"), "{out}");
    assert!(child.wait().unwrap().success());
}

#[test]
fn environment_overrides_reach_only_the_target_program() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let pid = std::process::id();
    let key = format!("CRAFT_PTY_TARGET_{pid}");
    let dir = std::env::temp_dir().join(format!("craft-pty-helper-env-{pid}"));
    std::fs::create_dir(&dir).unwrap();
    let wrapper = dir.join("wrapper");
    symlink(helper(), dir.join("real")).unwrap();
    let mut script = format!("#!{FALLBACK_SHELL}\nif printenv {key} >/dev/null; then exit 17; fi\n");
    script.push_str("exec \"${0%/*}/real\" \"$@\"\n");
    std::fs::write(&wrapper, script).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let shell = Spawn::new(FALLBACK_SHELL).arg("-c").arg(format!("printenv {key}")).env(key, "target-only");
    let (pty, mut child) = shell.spawn(&wrapper).unwrap();
    let mut lp = PtyLoop::new(pty, 4096).unwrap();
    assert!(contains(&read_to_close(&mut lp), b"target-only"));
    assert!(child.wait().unwrap().success());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_helper_that_does_not_read_or_answer_times_out_and_is_reaped() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("craft-pty-helper-timeout-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let helper = dir.join("helper");
    std::fs::write(&helper, format!("#!{FALLBACK_SHELL}\necho \"$$\" >\"$0.pid\"\nexec sleep 10\n")).unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let error = Spawn::new(FALLBACK_SHELL)
        .env("CRAFT_PTY_TEST_INPUT", "x".repeat(128 * 1024))
        .launch_timeout(Duration::from_millis(500))
        .spawn(&helper)
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    let recorded = std::fs::read_to_string(dir.join("helper.pid")).unwrap();
    let pid = Pid::from_raw(recorded.trim().parse().unwrap()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while test_kill_process(pid).is_ok() && Instant::now() < deadline {
        // test-lint: allow sleep process exit is polled with a deadline because the launch worker owns the child
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(test_kill_process(pid), Err(rustix::io::Errno::SRCH));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn resize_changes_the_size_the_program_sees() {
    let (mut lp, mut child) = sh("echo ready; read x; stty size");
    read_until(&mut lp, b"ready");
    lp.pty().resize(PtySize::cells(40, 120)).unwrap();
    assert_eq!(lp.pty().size().unwrap(), PtySize::cells(40, 120));
    lp.input().try_push(b"\n").unwrap();
    let out = read_to_close(&mut lp);
    assert!(contains(&out, b"40 120"), "{}", String::from_utf8_lossy(&out));
    assert!(child.wait().unwrap().success());
}

#[test]
fn hangup_ends_the_program_and_its_jobs() {
    let (mut lp, mut child) = sh("sleep 600 & echo ready; wait");
    read_until(&mut lp, b"ready");
    child.hangup().unwrap();
    assert_eq!(child.wait().unwrap().signal(), Some(rustix::process::Signal::HUP.as_raw()));
    // The background job got the signal too: nothing holds the terminal open.
    read_to_close(&mut lp);
    // Signals after the program was waited for go nowhere.
    child.hangup().unwrap();
    child.kill().unwrap();
}

#[test]
fn kill_ends_jobs_that_ignore_hangup() {
    // The shell and its job ignore SIGHUP, so only a signal sent to the whole group ends the job.
    let (mut lp, mut child) = sh("trap '' HUP; sleep 600 & echo ready; wait");
    read_until(&mut lp, b"ready");
    child.kill().unwrap();
    assert_eq!(child.wait().unwrap().signal(), Some(rustix::process::Signal::KILL.as_raw()));
    // Nothing holds the terminal open.
    read_to_close(&mut lp);
}

#[cfg(not(any(target_os = "openbsd", target_os = "redox", target_os = "cygwin", target_os = "horizon")))]
#[test]
fn kill_ends_a_job_that_survives_its_group_leader() {
    use rustix::process::{WaitId, WaitIdOptions};

    let (mut lp, mut child) = sh("(trap '' HUP; echo ready; exec sleep 600) & wait");
    assert!(contains(&read_until(&mut lp, b"ready"), b"ready"));
    child.hangup().unwrap();
    let pid = Pid::from_raw(child.pid() as i32).unwrap();
    // Wait for the shell's exit without reaping it, so its group id cannot be reused.
    rustix::process::waitid(WaitId::Pid(pid), WaitIdOptions::EXITED | WaitIdOptions::NOWAIT).unwrap();
    child.kill().unwrap();
    // The job ignored SIGHUP, so only SIGKILL to the group closes the terminal.
    read_to_close(&mut lp);
    assert_eq!(child.wait().unwrap().signal(), Some(rustix::process::Signal::HUP.as_raw()));
}

#[test]
fn a_master_handed_to_another_owner_keeps_the_session() {
    let (lp, mut child) = sh("echo first; read x; echo second");
    let master = lp.into_pty().into_master();
    // A descriptor received from another process can arrive blocking and inheritable.
    let flags = rustix::fs::fcntl_getfl(&master).unwrap();
    rustix::fs::fcntl_setfl(&master, flags - OFlags::NONBLOCK).unwrap();
    let fd_flags = rustix::io::fcntl_getfd(&master).unwrap();
    rustix::io::fcntl_setfd(&master, fd_flags - FdFlags::CLOEXEC).unwrap();
    let pty = Pty::adopt(master).unwrap();
    assert!(rustix::fs::fcntl_getfl(&pty).unwrap().contains(OFlags::NONBLOCK));
    assert!(rustix::io::fcntl_getfd(&pty).unwrap().contains(FdFlags::CLOEXEC));
    let mut lp = craft_pty::PtyLoop::new(pty, 1024).unwrap();
    read_until(&mut lp, b"first");
    lp.input().try_push(b"\n").unwrap();
    let out = read_to_close(&mut lp);
    assert!(contains(&out, b"second"), "{}", String::from_utf8_lossy(&out));
    assert!(child.wait().unwrap().success());
}
