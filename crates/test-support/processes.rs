//! The runtime processes of a test's data folders, shared by both crates' test trees with
//! `#[path = "…/test-support/processes.rs"] mod processes;` beside their `timing` module.
//!
//! Every process EVY starts for a runtime works in that runtime's workspace, inside the host's
//! data folder, so a process whose working folder is inside a test's data folder belongs to the
//! test.

#![allow(dead_code, reason = "each including test tree uses a different part")]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use evy_host::config::DataLayout;

use super::timing::TIMING;

/// Ends every runtime process working inside its data folders on drop (also on panic), then
/// opens the gates staged there, which are sealed read-only, so the folders can be removed.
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

    /// None of this test's runtime processes is left.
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
        signal_under(&self.roots, libc::SIGKILL);
        for root in &self.roots {
            let policies = DataLayout::new(root).policies_dir();
            for entry in std::fs::read_dir(policies).into_iter().flatten().flatten() {
                let _ = unseal_dir(&entry.path());
            }
        }
    }
}

/// Makes a sealed directory writable again, as the owner could.
pub fn unseal_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = evy_host::contracts::FILES.private_dir_mode;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode))
}

/// Sends `signal` to every process working inside `roots` and to its process group (the
/// runtimes lead their own groups).
#[expect(unsafe_code, reason = "libc::getpgid and libc::kill FFI calls")]
pub fn signal_under(roots: &[PathBuf], signal: i32) {
    for (pid, _) in processes_under(roots) {
        // SAFETY: `getpgid` reads a process attribute; no memory is involved.
        let group = unsafe { libc::getpgid(pid as libc::pid_t) };
        if group > 0 {
            evy_host::runtime::process::signal_group(group as u32, signal);
        }
        // SAFETY: `kill` signals one process; no memory is involved.
        unsafe { libc::kill(pid as libc::pid_t, signal) };
    }
}

/// Ends every process working inside `roots`: SIGTERM, up to `grace` for them to exit, then
/// SIGKILL to whatever is left.
pub async fn end_processes_under(roots: &[PathBuf], grace: Duration) {
    signal_under(roots, libc::SIGTERM);
    let deadline = Instant::now() + grace;
    while !processes_under(roots).is_empty() && Instant::now() < deadline {
        tokio::time::sleep(TIMING.poll()).await;
    }
    signal_under(roots, libc::SIGKILL);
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
