//! Runtime child processes: each runtime runs in its own process group, which a stop signals as a
//! whole (gracefully first, then for good). A long-lived child is recorded in the data folder
//! (pid, start time and command line), so a host that starts after a crash can end what the last
//! one left running, and never signals an unrelated process that was given the same pid.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use super::write_atomic;

/// How a runtime child is started: exactly this program, arguments, folder and environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// The child's whole environment.
    pub env: Vec<(OsString, OsString)>,
}

impl LaunchSpec {
    /// The command, in a process group of its own.
    pub fn command(&self) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(&self.program);
        command
            .args(&self.args)
            .current_dir(&self.cwd)
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .process_group(0);
        command
    }

    /// The value the child gets for `name`.
    pub fn env_value(&self, name: &str) -> Option<&OsStr> {
        self.env
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_os_str())
    }

    /// The command line, for logs and the debug panel.
    pub fn describe(&self) -> String {
        std::iter::once(self.program.to_string_lossy().into_owned())
            .chain(self.args.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Sends `signal` to process group `group`. False if no process of it is left.
pub fn signal_group(group: u32, signal: i32) -> bool {
    let Ok(group) = libc::pid_t::try_from(group) else {
        return false;
    };
    if group <= 0 {
        return false;
    }
    // SAFETY: `kill` with a negative pid signals that process group; no memory is involved.
    unsafe { libc::kill(-group, signal) == 0 }
}

/// Some process of group `group` still exists.
pub fn group_alive(group: u32) -> bool {
    let Ok(group) = libc::pid_t::try_from(group) else {
        return false;
    };
    if group <= 0 {
        return false;
    }
    // SAFETY: signal 0 only checks that the group exists.
    let found = unsafe { libc::kill(-group, 0) } == 0;
    found || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Asks group `group` to stop (SIGTERM), waits up to `grace`, then kills what is left. True if
/// it stopped within the grace.
pub async fn stop_group(group: u32, grace: Duration, poll: Duration) -> bool {
    if !signal_group(group, libc::SIGTERM) {
        return true;
    }
    if wait_gone(group, grace, poll).await {
        return true;
    }
    signal_group(group, libc::SIGKILL);
    wait_gone(group, grace, poll).await;
    false
}

/// Waits up to `limit` for group `group` to be gone.
pub async fn wait_gone(group: u32, limit: Duration, poll: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        if !group_alive(group) {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(poll).await;
    }
}

/// What identifies a running process beyond its pid: when it started, and a text its command
/// line contains (the install folder it runs from). The text survives the `exec` a launcher
/// script makes; the start time does not change with it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessRecord {
    pub pid: u32,
    /// As the system reports it (seconds since the epoch).
    pub start_time: u64,
    pub marker: String,
}

/// `pid`'s start time and command line, if it runs.
fn inspect(pid: u32) -> Option<(u64, Vec<String>)> {
    let mut system = System::new().ok()?;
    let target = Pid::from_u32(pid);
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[target]),
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    let process = system.process(target)?;
    Some((
        process.start_time(),
        process
            .cmd()
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect(),
    ))
}

/// The group leader of `pid`'s group, if `pid` leads one.
fn leads_group(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: `getpgid` reads a process attribute; no memory is involved.
    unsafe { libc::getpgid(pid) == pid }
}

impl ProcessRecord {
    /// The running process `pid`, recognised later by `marker`.
    pub fn new(pid: u32, marker: impl Into<String>) -> Result<ProcessRecord> {
        let (start_time, _) =
            inspect(pid).with_context(|| format!("process {pid} is not running"))?;
        Ok(ProcessRecord {
            pid,
            start_time,
            marker: marker.into(),
        })
    }

    /// Writes the record to `path`.
    pub fn write(&self, path: &Path) -> Result<()> {
        let bytes = serde_json::to_vec(self).context("encoding a process record")?;
        write_atomic(path, &bytes)
    }

    /// The record at `path`, if there is a readable one.
    pub fn read(path: &Path) -> Option<ProcessRecord> {
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// The recorded process still runs: the pid started at the recorded time, its command line
    /// contains the marker, and it still leads its process group.
    pub fn is_running(&self) -> bool {
        inspect(self.pid).is_some_and(|(start_time, command)| {
            start_time == self.start_time && command.iter().any(|arg| arg.contains(&self.marker))
        }) && leads_group(self.pid)
    }
}

/// Ends the process group recorded at `path` if its leader is still the recorded process, and
/// removes the record. True if something was ended.
pub async fn end_recorded(path: &Path, grace: Duration, poll: Duration) -> Result<bool> {
    let Some(record) = ProcessRecord::read(path) else {
        return remove_record(path).map(|()| false);
    };
    let ended = if record.is_running() {
        stop_group(record.pid, grace, poll).await;
        true
    } else {
        false
    };
    remove_record(path)?;
    Ok(ended)
}

fn remove_record(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        shell: String,
        stops_on_term: String,
        ignores_term: String,
        unrelated: String,
        grace_ms: u64,
        short_grace_ms: u64,
        poll_ms: u64,
        record: String,
    }

    static F: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/process.json"
        ))
        .expect("process fixture")
    });

    fn grace() -> Duration {
        Duration::from_millis(F.grace_ms)
    }

    fn poll() -> Duration {
        Duration::from_millis(F.poll_ms)
    }

    /// Starts `script` in its own process group; the child is reaped in the background.
    fn start(script: &str) -> u32 {
        let mut child = tokio::process::Command::new(&F.shell)
            .arg("-c")
            .arg(script)
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        pid
    }

    /// The record of `pid`, recognised by its script, once `sh` runs it.
    async fn recorded(pid: u32, script: &str) -> ProcessRecord {
        loop {
            if inspect(pid).is_some_and(|(_, command)| command.iter().any(|arg| arg == script)) {
                return ProcessRecord::new(pid, script).unwrap();
            }
            tokio::time::sleep(poll()).await;
        }
    }

    #[tokio::test]
    async fn a_stop_ends_the_group_gracefully_or_for_good() {
        let gentle = start(&F.stops_on_term);
        assert!(group_alive(gentle));
        assert!(stop_group(gentle, grace(), poll()).await);
        assert!(!group_alive(gentle));

        let stubborn = start(&F.ignores_term);
        // Let the shell install its trap first.
        tokio::time::sleep(Duration::from_millis(F.short_grace_ms)).await;
        assert!(!stop_group(stubborn, Duration::from_millis(F.short_grace_ms), poll()).await);
        assert!(!group_alive(stubborn));
    }

    #[tokio::test]
    async fn a_process_left_by_a_crashed_host_is_ended_at_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(&F.record);
        let pid = start(&F.stops_on_term);
        recorded(pid, &F.stops_on_term).await.write(&path).unwrap();
        // The host that started it is gone; the next one finds the record.
        assert!(ProcessRecord::read(&path).unwrap().is_running());
        assert!(end_recorded(&path, grace(), poll()).await.unwrap());
        assert!(!group_alive(pid));
        assert!(!path.exists());
        // Nothing recorded: nothing to do.
        assert!(!end_recorded(&path, grace(), poll()).await.unwrap());
    }

    #[tokio::test]
    async fn a_reused_pid_is_never_signalled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(&F.record);
        let unrelated = start(&F.unrelated);
        let now = recorded(unrelated, &F.unrelated).await;
        // The record names this pid, but another process owned it: one started at another time,
        // or one running something else.
        for record in [
            ProcessRecord {
                start_time: now.start_time.saturating_sub(1),
                ..now.clone()
            },
            ProcessRecord {
                marker: F.stops_on_term.clone(),
                ..now.clone()
            },
        ] {
            record.write(&path).unwrap();
            assert!(!record.is_running());
            assert!(!end_recorded(&path, grace(), poll()).await.unwrap());
            assert!(group_alive(unrelated), "the unrelated process still runs");
            assert!(!path.exists());
        }
        assert!(stop_group(unrelated, grace(), poll()).await);
    }
}
