//! Process groups by number: what a child and everything it started share, to signal them at once.
//! [`new_session`] gives a child one of its own.

use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};

/// `pid` for a system call: `None` for 0, which would name the caller's own group, and for a
/// number no process can have.
pub(crate) fn raw_pid(pid: u32) -> Option<Pid> {
    i32::try_from(pid).ok().and_then(Pid::from_raw)
}

/// What became of a signal to a process group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub(crate) enum Signalled {
    Sent,
    /// No process of it is left.
    Gone,
    /// What is left of it is not EVY's to signal: a command that runs as root, or on macOS a process
    /// that ended and was not waited for yet.
    Refused,
}

/// Sends `signal` to process group `group`.
pub(crate) fn signal_group(group: u32, signal: Signal) -> Signalled {
    match raw_pid(group).map(|group| kill_process_group(group, signal)) {
        Some(Ok(())) => Signalled::Sent,
        Some(Err(Errno::PERM)) => Signalled::Refused,
        Some(Err(_)) | None => Signalled::Gone,
    }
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
