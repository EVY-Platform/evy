//! The runtime processes of a test's data folders.
//!
//! Every process EVY starts for a runtime works in that runtime's workspace, inside the host's
//! data folder, so a process whose working folder is inside a test's data folder belongs to the
//! test.

use std::path::{Path, PathBuf};
use std::time::Instant;

use rustix::process::{Pid, Signal, getpgid, kill_process, kill_process_group, test_kill_process};

use crate::timing::TIMING;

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
        let deadline = Instant::now() + TIMING.timeout();
        loop {
            let left = self.left();
            if left.is_empty() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "runtime processes left: {left:?}"
            );
            tokio::time::sleep(TIMING.poll()).await;
        }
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
    for (pid, _) in processes_under(roots) {
        let Some(pid) = raw_pid(pid) else {
            continue;
        };
        if let Ok(group) = getpgid(Some(pid)) {
            let _ = kill_process_group(group, Signal::KILL);
        }
        let _ = kill_process(pid, Signal::KILL);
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

/// Kills process `pid`, if it still runs.
pub fn kill(pid: u32) {
    if let Some(pid) = raw_pid(pid) {
        let _ = kill_process(pid, Signal::KILL);
    }
}

/// `(pid, command line)` of every process of this user, other than this one, whose working
/// folder is inside one of `roots`.
pub fn processes_under(roots: &[PathBuf]) -> Vec<(u32, String)> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    // The working folders the system reports are canonical (`/private/var/…` on macOS).
    let roots: Vec<PathBuf> = roots
        .iter()
        .map(|r| std::fs::canonicalize(r).unwrap_or_else(|_| r.clone()))
        .collect();
    let Ok(mut system) = System::new() else {
        return Vec::new();
    };
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cwd(UpdateKind::Always)
            .with_cmd(UpdateKind::Always),
    );
    let own = std::process::id();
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
