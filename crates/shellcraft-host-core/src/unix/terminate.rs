//! Linux cleanup for job-control groups in the terminal's original session.

use std::fs;
use std::io;

use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};

const SWEEPS: usize = 3;

/// The caller retains the waitable shell leader until after the sweep, so its session ID stays
/// reserved. Each signal uses a process descriptor acquired before rechecking session membership.
pub(super) fn remaining_jobs(leader: u32) -> io::Result<()> {
    let Some(session) = i32::try_from(leader).ok().filter(|&pid| pid > 0).and_then(Pid::from_raw) else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid terminal process identifier"));
    };
    let mut error = None;
    for _ in 0..SWEEPS {
        let mut found = false;
        for entry in fs::read_dir("/proc")? {
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|text| text.parse().ok()).filter(|&pid| pid > 0).and_then(Pid::from_raw) else { continue };
            if pid == session || !is_live_member(pid, session) {
                continue;
            }
            match stop_member(pid, session) {
                Ok(stopped) => found |= stopped,
                Err(problem) => {
                    error.get_or_insert(problem);
                }
            }
        }
        if !found {
            break;
        }
    }
    error.map_or(Ok(()), Err)
}

fn stop_member(pid: Pid, session: Pid) -> io::Result<bool> {
    let handle = match pidfd_open(pid, PidfdFlags::empty()) {
        Ok(handle) => handle,
        Err(Errno::SRCH) => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if !is_live_member(pid, session) {
        return Ok(false);
    }
    match pidfd_send_signal(&handle, Signal::KILL) {
        Ok(()) => Ok(true),
        Err(Errno::SRCH) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn is_live_member(pid: Pid, session: Pid) -> bool {
    let Ok(stat) = fs::read(format!("/proc/{}/stat", pid.as_raw_pid())) else { return false };
    // The command name may contain spaces, closing parentheses, or bytes outside UTF-8.
    let Some(close) = stat.iter().rposition(|&byte| byte == b')') else { return false };
    let mut fields = stat[close + 1..].split(|byte| byte.is_ascii_whitespace()).filter(|field| !field.is_empty());
    if matches!(fields.next(), None | Some(b"Z" | b"X")) {
        return false;
    }
    // The IDs after the state are parent, group, and session, in that order.
    let sid = fields.nth(2).and_then(|field| std::str::from_utf8(field).ok()).and_then(|field| field.parse::<i32>().ok());
    sid == Some(session.as_raw_pid())
}
