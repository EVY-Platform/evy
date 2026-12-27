//! Process groups by number: what a child and everything it started share, to signal them at once.
//! [`new_session`] gives a child one of its own.

use std::time::{Duration, Instant};

use rustix::io::Errno;
use rustix::process::{
    Pid, Signal, kill_process_group, test_kill_process, test_kill_process_group,
};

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

/// Kills a process group. A process that is just being started can miss a signal to its group, so it is
/// sent at each look until nothing is left.
#[derive(Debug)]
pub(crate) struct Killing {
    group: u32,
    /// No process has the group's number: its leader ended and was waited for.
    leaderless: bool,
}

impl Killing {
    pub(crate) fn of(group: u32) -> Killing {
        Killing {
            group,
            leaderless: false,
        }
    }

    /// Its leader was waited for: a process with its number is another one from now on.
    pub(crate) fn leader_waited_for(&mut self) {
        self.leaderless = true;
    }

    /// Kills what runs of it, and says what was left to end.
    pub(crate) fn look(&mut self) -> Signalled {
        let led = raw_pid(self.group)
            .is_some_and(|pid| matches!(test_kill_process(pid), Ok(()) | Err(Errno::PERM)));
        if led && self.leaderless {
            // No process gets the number of a group that is there: this one leads another.
            return Signalled::Gone;
        }
        self.leaderless = !led;
        signal_group(self.group, Signal::KILL)
    }
}

/// Whether a process group is gone within `limit`, by a look every `poll`: a process can join it at any
/// time, so no exit says that it is empty.
pub(crate) async fn gone_within(
    limit: Duration,
    poll: Duration,
    mut gone: impl FnMut() -> bool,
) -> bool {
    let looking = async {
        let mut looks = tokio::time::interval(poll);
        while !gone() {
            looks.tick().await;
        }
    };
    tokio::time::timeout(limit, looking).await.is_ok()
}

/// Has `look` kill a group every `poll` until nothing is left of it, for `limit` at most, on this thread:
/// for who cannot await. What was left at the last look. A group of which nothing ever was EVY's to end
/// is left at once: a command that already runs as root ends by its own limits and holds a lock of its own.
pub(crate) fn end_group_now(
    mut look: impl FnMut() -> Signalled,
    limit: Duration,
    poll: Duration,
) -> Signalled {
    let deadline = Instant::now() + limit;
    let (mut ours, mut refused) = (false, false);
    loop {
        let left = look();
        match left {
            Signalled::Gone => return left,
            Signalled::Sent => ours = true,
            // An ended process is refused too, until it was waited for.
            Signalled::Refused if refused && !ours => return left,
            Signalled::Refused => refused = true,
        }
        if deadline <= Instant::now() {
            return left;
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "a drop cannot await, and only a look says that a process group is empty"
        )]
        std::thread::sleep(poll);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;

    use evy_test_support::timing::TIMING;
    use evy_test_support::waits;

    use super::*;

    /// Each process starts the next and ends, so most signals to their group miss one that is just
    /// starting. They go on until the folder is gone. A shell that nests too deep makes place for a new one.
    const CHAIN: &str = "next() { [ -e pid ] || exit; [ $1 -lt 100 ] || exec /bin/sh chain; \
                         next $(($1 + 1)) & }; next 0";
    /// One signal in a round is not enough in most rounds, so it is never enough in all.
    pub(crate) const ROUNDS: usize = 8;

    /// Looks so often that one signal reaches the chain well within a short limit.
    pub(crate) fn often() -> Duration {
        TIMING.poll() / 100
    }

    /// A folder, and a script that starts a chain of processes in it and waits. It ignores SIGTERM, and
    /// so do they.
    pub(crate) fn chain() -> (tempfile::TempDir, String) {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("chain"), CHAIN).unwrap();
        let script = format!(
            "trap '' TERM; cd '{}'; mkfifo go; echo $$ > pid.new; mv pid.new pid; \
             (/bin/sh chain) > /dev/null 2>&1; read -r line < go",
            folder.path().display()
        );
        (folder, script)
    }

    /// The process id a script wrote to `pid` in `folder`.
    pub(crate) async fn started(folder: &Path) -> u32 {
        let file = folder.join("pid");
        waits::until_some("the command runs", TIMING.timeout(), || {
            std::fs::read_to_string(&file).ok()?.trim().parse().ok()
        })
        .await
    }

    #[test]
    fn a_process_that_got_the_number_of_an_ended_group_is_left_alone() {
        let mut other = std::process::Command::new("cat");
        std::os::unix::process::CommandExt::process_group(&mut other, 0);
        let mut other = other.stdin(std::process::Stdio::piped()).spawn().unwrap();
        let mut killing = Killing::of(other.id());
        killing.leader_waited_for();
        assert_eq!(killing.look(), Signalled::Gone);
        assert_eq!(killing.look(), Signalled::Gone);
        drop(other.stdin.take());
        assert!(other.wait().unwrap().success(), "it was killed");
    }
}
