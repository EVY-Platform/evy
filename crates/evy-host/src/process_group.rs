//! Process groups by number: what a child and everything it started share, to signal them at once.
//! [`new_session`] gives a child one of its own.

use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};

/// `pid` for a system call: `None` for 0, which would name the caller's own group, and for a
/// number no process can have.
pub(crate) fn raw_pid(pid: u32) -> Option<Pid> {
    i32::try_from(pid).ok().and_then(Pid::from_raw)
}

/// Sends `signal` to process group `group`. False if no process of it is left.
pub(crate) fn signal_group(group: u32, signal: Signal) -> bool {
    raw_pid(group).is_some_and(|group| kill_process_group(group, signal).is_ok())
}

/// Starts `command` in a new session: it leads a process group of its own and has no terminal, so
/// neither a Ctrl-C to EVY's terminal nor a question on it can reach what `command` starts.
#[expect(unsafe_code, reason = "pre_exec hook that calls setsid in the child")]
pub(crate) fn new_session(command: &mut tokio::process::Command) {
    // SAFETY: the hook makes one system call, `setsid`, which is async-signal-safe, and neither
    // allocates nor touches memory of the parent.
    unsafe {
        command.pre_exec(|| {
            rustix::process::setsid()?;
            Ok(())
        });
    }
}

/// Whether process group `group` has a process left, even one EVY may not signal.
pub(crate) fn group_alive(group: u32) -> bool {
    raw_pid(group)
        .is_some_and(|group| matches!(test_kill_process_group(group), Ok(()) | Err(Errno::PERM)))
}
