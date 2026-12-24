//! The runtime processes of a test's data folders.
//!
//! Every process EVY starts for a runtime works in that runtime's workspace, inside the host's
//! data folder, so a process whose working folder is inside a test's data folder belongs to the
//! test.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rustix::process::{Pid, Signal, getpgid, kill_process, kill_process_group, test_kill_process};

use crate::timing::TIMING;
use crate::waits;

/// Ends every runtime process working inside its data folders on drop (also on panic).
#[derive(Debug)]
pub struct RuntimeGuard {
    roots: Vec<PathBuf>,
}

impl RuntimeGuard {
    pub fn new<P: AsRef<Path>>(roots: impl IntoIterator<Item = P>) -> RuntimeGuard {
        RuntimeGuard {
            roots: roots
                .into_iter()
                .map(|r| r.as_ref().to_path_buf())
                .collect(),
        }
    }

    /// `(pid, command line)` of every runtime process still running.
    pub fn left(&self) -> Vec<(u32, String)> {
        processes_under(&self.roots)
    }

    pub async fn assert_none_left(&self) {
        // A stopped runtime's last children may still be exiting for a moment.
        let mut left = Vec::new();
        let none = waits::reached(TIMING.timeout(), || {
            left = self.left();
            left.is_empty()
        });
        assert!(none.await, "runtime processes left: {left:?}");
    }
}

impl Drop for RuntimeGuard {
    fn drop(&mut self) {
        kill_under(&self.roots);
    }
}

/// Kills every process working inside `roots` and its process group (the runtimes lead their own
/// groups).
fn kill_under(roots: &[PathBuf]) {
    for (id, _) in processes_under(roots) {
        let Some(pid) = raw_pid(id) else {
            continue;
        };
        if let Ok(group) = getpgid(Some(pid)) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a group that ended meanwhile is what this wants"
            )]
            let _ = kill_process_group(group, Signal::KILL);
        }
        kill(id);
    }
}

/// `pid` for a system call, unless it is 0 or no process can have it.
fn raw_pid(pid: u32) -> Option<Pid> {
    i32::try_from(pid).ok().and_then(Pid::from_raw)
}

/// Whether process `pid` exists; one that ended and was not reaped still does.
pub fn alive(pid: u32) -> bool {
    raw_pid(pid).is_some_and(|pid| test_kill_process(pid).is_ok())
}

/// Waits up to `limit` for process `pid` to be gone and reaped; `what` names the end it must not
/// outlive.
pub async fn assert_exits(pid: u32, limit: Duration, what: &str) {
    let exited = waits::reached(limit, || !alive(pid)).await;
    assert!(exited, "process {pid} outlived {what}");
}

/// The process id a process wrote to `file`.
pub fn read_pid_file(file: &Path) -> u32 {
    let text = std::fs::read_to_string(file).expect("the pid file is readable");
    text.trim().parse().expect("the pid file holds a number")
}

/// Kills process `pid`, if it still runs.
pub fn kill(pid: u32) {
    if let Some(pid) = raw_pid(pid) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a process that ended meanwhile is what this wants"
        )]
        let _ = kill_process(pid, Signal::KILL);
    }
}

/// `(pid, command line)` of every process of this user, other than this one, whose working
/// folder is inside one of `roots`. Panics when the system cannot list them.
pub fn processes_under(roots: &[PathBuf]) -> Vec<(u32, String)> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    // The working folders the system reports are canonical (`/private/var/…` on macOS).
    let roots: Vec<PathBuf> = roots
        .iter()
        .map(|r| std::fs::canonicalize(r).unwrap_or_else(|_| r.clone()))
        .collect();
    let mut system = System::new().expect("a system monitor");
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cwd(UpdateKind::Always)
            .with_cmd(UpdateKind::Always),
    );
    let own = std::process::id();
    // An empty list would pass for "nothing left running".
    assert!(
        system.process(sysinfo::Pid::from_u32(own)).is_some(),
        "the system monitor did not list this process"
    );
    system
        .processes()
        .iter()
        .filter(|(pid, _)| pid.as_u32() != own)
        .filter_map(|(pid, process)| {
            let cwd = process.cwd()?;
            roots.iter().any(|root| cwd.starts_with(root)).then(|| {
                let cmd: Vec<String> = process
                    .cmd()
                    .iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                (pid.as_u32(), cmd.join(" "))
            })
        })
        .collect()
}
