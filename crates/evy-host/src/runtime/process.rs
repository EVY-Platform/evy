//! Runtime child processes: each runtime runs in its own process group, which a stop signals as a
//! whole (gracefully first, then for good). A long-lived child is recorded in the data folder
//! (pid, start time and command line), so a host that starts after a crash can end what the last
//! one left running, and never signals an unrelated process that was given the same pid. What the
//! runtime's commands leave running outside that group is found by its mark (`runtime::marks`).

#[cfg(test)]
use std::ffi::OsStr;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use rustix::io::Errno;
use rustix::process::{
    Pid as UnixPid, Signal, getpgid, kill_process_group, test_kill_process_group,
};
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::log::LogSink;
use crate::runtime::files::{path_text, write_atomic};
use crate::runtime_names::RuntimeKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// The child's whole environment.
    pub env: Vec<(OsString, OsString)>,
}

impl LaunchSpec {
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

    #[cfg(test)]
    pub(crate) fn env_value(&self, name: &str) -> Option<&OsStr> {
        self.env
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_os_str())
    }

    pub(crate) fn describe(&self) -> String {
        std::iter::once(self.program.to_string_lossy().into_owned())
            .chain(self.args.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// `pid` for a system call: `None` for 0, which would name the caller's own group, and for a
/// number no process can have.
pub fn raw_pid(pid: u32) -> Option<UnixPid> {
    i32::try_from(pid).ok().and_then(UnixPid::from_raw)
}

/// Sends `signal` to process group `group`. False if no process of it is left.
pub(crate) fn signal_group(group: u32, signal: Signal) -> bool {
    raw_pid(group).is_some_and(|group| kill_process_group(group, signal).is_ok())
}

/// Whether process group `group` has a process left, even one EVY may not signal.
pub(crate) fn group_alive(group: u32) -> bool {
    raw_pid(group)
        .is_some_and(|group| matches!(test_kill_process_group(group), Ok(()) | Err(Errno::PERM)))
}

/// Asks group `group` to stop (SIGTERM), waits up to `grace`, then kills what is left. True if
/// it stopped within the grace.
pub async fn stop_group(group: u32, grace: Duration, poll: Duration) -> bool {
    if !signal_group(group, Signal::TERM) {
        return true;
    }
    if wait_gone(group, grace, poll).await {
        return true;
    }
    signal_group(group, Signal::KILL);
    wait_gone(group, grace, poll).await;
    false
}

async fn wait_gone(group: u32, limit: Duration, poll: Duration) -> bool {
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
pub(crate) struct ProcessRecord {
    pub pid: u32,
    /// As the system reports it (seconds since the epoch).
    pub start_time: u64,
    pub marker: String,
}

/// What one look at a process shows: its start time and command line, if it runs.
type Inspected = Option<(u64, Vec<String>)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    /// Started at the recorded time, and its command line contains the marker.
    Recorded,
    /// Gone, started at another time, or running something else.
    Other,
    /// Started at the recorded time, but its command line reads empty: it may be replacing
    /// itself with another program (macOS `/bin/sh` re-executes itself as bash just after it
    /// starts, and shows no command line meanwhile).
    Unreadable,
}

fn inspect(pid: u32) -> Inspected {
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

fn leads_group(pid: u32) -> bool {
    raw_pid(pid).is_some_and(|pid| getpgid(Some(pid)) == Ok(pid))
}

impl ProcessRecord {
    pub fn new(pid: u32, marker: impl Into<String>) -> Result<ProcessRecord> {
        let (start_time, _) =
            inspect(pid).with_context(|| format!("process {pid} is not running"))?;
        Ok(ProcessRecord {
            pid,
            start_time,
            marker: marker.into(),
        })
    }

    pub fn write(&self, path: &Path) -> Result<()> {
        let bytes = serde_json::to_vec(self).context("encoding a process record")?;
        write_atomic(path, &bytes)
    }

    pub fn read(path: &Path) -> Option<ProcessRecord> {
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn look(&self, inspected: Inspected) -> Look {
        match inspected {
            Some((start_time, _)) if start_time != self.start_time => Look::Other,
            Some((_, command)) if command.is_empty() => Look::Unreadable,
            Some((_, command)) if command.iter().any(|arg| arg.contains(&self.marker)) => {
                Look::Recorded
            }
            Some(_) | None => Look::Other,
        }
    }

    #[cfg(test)]
    async fn is_running(&self, settle: Duration, poll: Duration) -> bool {
        self.is_running_by(settle, poll, inspect).await
    }

    /// The recorded process still runs, as `inspect` shows the pid: it started at the recorded
    /// time, its command line contains the marker, and it still leads its process group. A pid
    /// that started at the recorded time but shows no command line is read again every `poll`
    /// for up to `settle`; still unreadable then, it is not taken for the recorded process. Any
    /// other answer is final at once.
    async fn is_running_by(
        &self,
        settle: Duration,
        poll: Duration,
        mut inspect: impl FnMut(u32) -> Inspected,
    ) -> bool {
        let deadline = tokio::time::Instant::now() + settle;
        loop {
            match self.look(inspect(self.pid)) {
                Look::Recorded => return leads_group(self.pid),
                Look::Other => return false,
                Look::Unreadable => {
                    let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                    if left.is_zero() {
                        return false;
                    }
                    tokio::time::sleep(poll.min(left)).await;
                }
            }
        }
    }
}

/// A process group a runtime's start has just spawned and its adapter already holds, so that a
/// stop ends it.
pub(crate) struct StartedGroup<'a> {
    pub kind: RuntimeKind,
    /// What runs in it, for the log and errors.
    pub name: &'a str,
    pub group: u32,
    /// The install folder it runs from.
    pub install: &'a Path,
    /// Where it is recorded.
    pub record: &'a Path,
    pub log: &'a LogSink,
}

impl StartedGroup<'_> {
    /// Records the group before anything else, so a host that starts after a crash can end it,
    /// then runs the start's remaining `steps`. If either fails, `steps` is dropped and `stop`
    /// runs before this returns.
    pub(crate) async fn finish<T>(
        self,
        steps: impl Future<Output = Result<T>>,
        stop: impl Future<Output = Result<LeftRunning>>,
    ) -> Result<T> {
        let StartedGroup { name, group, .. } = self;
        let component = self.kind.as_str();
        self.log
            .info(component, format!("started {name} (process {group})"));
        let ready = async move {
            path_text(self.install)
                .and_then(|marker| ProcessRecord::new(group, marker))
                .and_then(|record| record.write(self.record))
                .with_context(|| format!("recording {name}"))?;
            steps.await
        }
        .await;
        if ready.is_err()
            && let Err(e) = stop.await
        {
            self.log.error(
                component,
                format!("stopping {name} after a failed start: {e:#}"),
            );
        }
        ready
    }
}

/// Ends the process group recorded at `path` if its leader is still the recorded process, and
/// removes the record. True if something was ended. The group gets up to `grace` to stop after
/// each signal; a leader that shows no command line is read again every `poll` for up to
/// `settle`, and is never signalled if it still shows none.
pub(crate) async fn end_recorded(
    path: &Path,
    grace: Duration,
    settle: Duration,
    poll: Duration,
) -> Result<bool> {
    end_recorded_by(path, grace, settle, poll, inspect).await
}

async fn end_recorded_by(
    path: &Path,
    grace: Duration,
    settle: Duration,
    poll: Duration,
    inspect: impl FnMut(u32) -> Inspected,
) -> Result<bool> {
    let Some(record) = ProcessRecord::read(path) else {
        return remove_record(path).map(|()| false);
    };
    let ended = if record.is_running_by(settle, poll, inspect).await {
        stop_group(record.pid, grace, poll).await;
        true
    } else {
        false
    };
    remove_record(path)?;
    Ok(ended)
}

pub(super) fn remove_record(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
    }
}

/// What a stop left running: processes a command started that no longer carry EVY's mark, or
/// could not be inspected, by process id. EVY cannot tell them from the owner's own, so it does
/// not end them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeftRunning(pub Vec<u32>);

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
        /// How long a recorded process that shows no command line is read again.
        settle_ms: u64,
        /// How many looks show a process with no command line before it shows one again (fewer
        /// than the settle wait holds).
        unreadable_looks: usize,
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

    fn settle() -> Duration {
        Duration::from_millis(F.settle_ms)
    }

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
        let _leftovers = Leftovers(vec![pid]);
        recorded(pid, &F.stops_on_term).await.write(&path).unwrap();
        // The host that started it is gone; the next one finds the record.
        assert!(
            ProcessRecord::read(&path)
                .unwrap()
                .is_running(settle(), poll())
                .await
        );
        assert!(
            end_recorded(&path, grace(), settle(), poll())
                .await
                .unwrap()
        );
        assert!(!group_alive(pid));
        assert!(!path.exists());
        assert!(
            !end_recorded(&path, grace(), settle(), poll())
                .await
                .unwrap()
        );
    }

    /// A recorded process that shows no command line for a moment, as macOS `/bin/sh` does while
    /// it re-executes itself as bash, is read again and found.
    #[tokio::test]
    async fn a_command_line_unreadable_for_a_moment_is_read_again() {
        let pid = start(&F.unrelated);
        let _leftovers = Leftovers(vec![pid]);
        let record = recorded(pid, &F.unrelated).await;
        let mut looks = 0;
        let mid_exec = |_| {
            looks += 1;
            let command = if looks > F.unreadable_looks {
                vec![F.shell.clone(), F.unrelated.clone()]
            } else {
                Vec::new()
            };
            Some((record.start_time, command))
        };
        assert!(record.is_running_by(settle(), poll(), mid_exec).await);
        assert_eq!(looks, F.unreadable_looks + 1);
    }

    #[tokio::test]
    async fn a_process_that_stays_unreadable_is_never_signalled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(&F.record);
        let pid = start(&F.unrelated);
        let _leftovers = Leftovers(vec![pid]);
        let record = recorded(pid, &F.unrelated).await;
        record.write(&path).unwrap();
        let mut looks = 0;
        let unreadable = |_| {
            looks += 1;
            Some((record.start_time, Vec::new()))
        };
        let began = tokio::time::Instant::now();
        assert!(
            !end_recorded_by(&path, grace(), settle(), poll(), unreadable)
                .await
                .unwrap()
        );
        assert!(began.elapsed() >= settle());
        assert!(looks > 1, "read again");
        assert!(group_alive(pid), "never signalled");
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn any_other_look_is_final_at_once() {
        let record = ProcessRecord::new(std::process::id(), F.stops_on_term.clone()).unwrap();
        for seen in [
            None,
            Some((record.start_time.saturating_sub(1), Vec::new())),
            Some((
                record.start_time,
                vec![F.shell.clone(), F.unrelated.clone()],
            )),
        ] {
            let mut looks = 0;
            let look = |_| {
                looks += 1;
                seen.clone()
            };
            assert!(!record.is_running_by(settle(), poll(), look).await);
            assert_eq!(looks, 1, "{seen:?}");
        }
    }

    #[tokio::test]
    async fn a_reused_pid_is_never_signalled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(&F.record);
        let unrelated = start(&F.unrelated);
        let now = recorded(unrelated, &F.unrelated).await;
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
            assert!(!record.is_running(settle(), poll()).await);
            assert!(
                !end_recorded(&path, grace(), settle(), poll())
                    .await
                    .unwrap()
            );
            assert!(group_alive(unrelated), "the unrelated process still runs");
            assert!(!path.exists());
        }
        assert!(stop_group(unrelated, grace(), poll()).await);
    }

    struct Leftovers(Vec<u32>);

    impl Drop for Leftovers {
        fn drop(&mut self) {
            for &pid in &self.0 {
                signal_group(pid, Signal::KILL);
            }
        }
    }
}
