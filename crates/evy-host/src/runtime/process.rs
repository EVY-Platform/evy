//! Runtime child processes: each runtime runs in its own process group, which a stop signals as a
//! whole (gracefully first, then for good). A long-lived child is recorded in the data folder
//! (pid, start time and command line), so a host that starts after a crash can end what the last
//! one left running, and never signals an unrelated process that was given the same pid.
//!
//! **What commands leave running.** A command the gate lets run may leave processes behind (a
//! server started with `&`, Hermes' background option). They keep running while the runtime
//! runs, and end when it stops: on a switch, when EVY quits, and at cleanup after a crash. Each
//! launch writes a fresh mark file next to the runtime's process record ([`MarkPlace`]); the
//! gate gives every command two signs of it, which every process the command starts inherits,
//! whatever group or parent it ends up with:
//!
//! - an environment variable holding the mark's value. macOS does not show the environment of
//!   its own system programs (`sleep`, `sh`) to other processes, so this sign alone is not enough;
//! - the mark file held open on a fixed descriptor (the command's shell opens it first). Open
//!   files are visible for every process of the same user, on macOS through `proc_pidinfo`, on
//!   Linux through `/proc/<pid>/fd`. A file that is still open keeps its inode, so the file of an
//!   earlier launch can never be mistaken for this one's.
//!
//! A stop ends the processes of this user that carry either sign, and no other. A process whose
//! parent carries a sign but that carries none itself (it closed the file and dropped the
//! variable, or EVY cannot inspect it) is left running and logged once, without its command line.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(test)]
use std::ffi::OsStr;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use super::{path_text, write_atomic};
use crate::api::LogSink;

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
    #[cfg(test)]
    pub(crate) fn env_value(&self, name: &str) -> Option<&OsStr> {
        self.env
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_os_str())
    }

    /// The command line, for logs and the debug panel.
    pub(crate) fn describe(&self) -> String {
        std::iter::once(self.program.to_string_lossy().into_owned())
            .chain(self.args.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Sends `signal` to process group `group`. False if no process of it is left.
#[expect(unsafe_code, reason = "libc::kill FFI call")]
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
#[expect(unsafe_code, reason = "libc::kill FFI call")]
pub(crate) fn group_alive(group: u32) -> bool {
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

/// What one look at a recorded pid says about the recorded process.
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

/// `pid`'s start time and command line, if it runs.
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

/// The group leader of `pid`'s group, if `pid` leads one.
#[expect(unsafe_code, reason = "libc::getpgid FFI call")]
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

    /// What `inspected` (a look at the recorded pid) says about the recorded process.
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

    /// [`ProcessRecord::is_running_by`], looking at the pid the system's way.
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

/// [`end_recorded`], looking at the recorded pid with `inspect`.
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

fn remove_record(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
    }
}

// ---------------------------------------------------------------------------------------------
// What commands leave running
// ---------------------------------------------------------------------------------------------

/// Where a runtime keeps its command mark, and how a command carries it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkPlace {
    /// The mark file, next to the runtime's process record.
    pub path: PathBuf,
    /// The variable a command's environment carries the mark's value in.
    pub variable: String,
    /// The descriptor a command's shell holds the mark file open on (0–9: every shell takes it).
    pub descriptor: u8,
    /// macOS: `PROC_PIDFDVNODEINFO` of `<sys/proc_info.h>`, the `proc_pidfdinfo` flavor that
    /// describes an open file (the `libc` crate does not name it).
    pub macos_file_flavor: i32,
}

/// One launch's mark, as the gate applies it to every command.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct CommandMark {
    /// Set to `value` in every command's environment.
    pub variable: String,
    pub value: String,
    /// Shell text the gate puts before every command: it opens the mark file on the descriptor,
    /// and the command does not run if it cannot.
    pub prefix: String,
}

/// What a recorded mark identifies: its value, and the mark file itself.
#[derive(Debug)]
struct Mark {
    /// `<variable>=<value>`, as an environment lists it.
    entry: OsString,
    dev: u64,
    ino: u64,
    /// [`MarkPlace::macos_file_flavor`].
    #[cfg(target_os = "macos")]
    flavor: i32,
}

/// One look at this user's processes.
#[derive(Debug, Default)]
struct Scan {
    /// The pid and start time of each marked process.
    marked: BTreeMap<u32, u64>,
    /// Children of a marked process that carry no sign of the mark, or that EVY cannot inspect.
    unmarked_children: BTreeSet<u32>,
}

/// What [`MarkPlace::end`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Ending {
    /// How many marked processes it ended.
    pub ended: usize,
    /// Processes started from a marked one that carry no sign of the mark (or cannot be
    /// inspected): left running.
    pub left: Vec<u32>,
}

/// `text` as one word of a POSIX shell command.
fn shell_word(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

impl MarkPlace {
    /// Writes a fresh mark for a new launch (a new file, so a new inode) and returns how the gate
    /// applies it. The value is unique to this data folder and this launch.
    pub(crate) fn create(&self) -> Result<CommandMark> {
        let value = uuid::Uuid::new_v4().simple().to_string();
        let path = path_text(&self.path)?;
        write_atomic(&self.path, value.as_bytes())?;
        Ok(CommandMark {
            variable: self.variable.clone(),
            prefix: format!(
                "exec {}<{} || exit 126\n",
                self.descriptor,
                shell_word(path)
            ),
            value,
        })
    }

    /// The mark recorded now, if there is a readable one.
    fn recorded(&self) -> Option<Mark> {
        use std::os::unix::fs::MetadataExt as _;
        let file = std::fs::File::open(&self.path).ok()?;
        let meta = file.metadata().ok()?;
        let mut value = String::new();
        std::io::Read::read_to_string(&mut &file, &mut value).ok()?;
        let mut entry = OsString::from(&self.variable);
        entry.push("=");
        entry.push(value.trim());
        Some(Mark {
            entry,
            dev: meta.dev(),
            ino: meta.ino(),
            #[cfg(target_os = "macos")]
            flavor: self.macos_file_flavor,
        })
    }

    /// Ends every process of this user that carries the recorded mark: SIGTERM, up to `grace` to
    /// go (one started meanwhile gets it too), then SIGKILL. Removes the mark file afterwards.
    pub(crate) async fn end(&self, grace: Duration, poll: Duration) -> Result<Ending> {
        let Some(mark) = self.recorded() else {
            return remove_record(&self.path).map(|()| Ending::default());
        };
        let mut now = scan(&mark);
        let mut left: BTreeSet<u32> = now.unmarked_children.clone();
        // Each process (pid and start time) signalled: re-scanned before every signal, so a pid
        // that now names another process is never signalled.
        let mut signalled = BTreeSet::new();
        for (signal, wait) in [(libc::SIGTERM, grace), (libc::SIGKILL, grace)] {
            let deadline = tokio::time::Instant::now() + wait;
            while !now.marked.is_empty() && tokio::time::Instant::now() < deadline {
                for (&pid, &start) in &now.marked {
                    // SIGTERM once to each; SIGKILL until it is gone. One started meanwhile gets
                    // the same.
                    if signalled.insert((pid, start)) || signal == libc::SIGKILL {
                        signal_process(pid, signal);
                    }
                }
                tokio::time::sleep(poll).await;
                now = scan(&mark);
                left.extend(&now.unmarked_children);
            }
        }
        left.extend(now.marked.keys());
        let ended = signalled
            .into_iter()
            .filter(|(pid, _)| !left.contains(pid))
            .count();
        remove_record(&self.path)?;
        Ok(Ending {
            ended,
            left: left.into_iter().collect(),
        })
    }

    /// [`MarkPlace::end`], with what it did on `log`: the processes left running are named by
    /// their pid alone, in one warning.
    pub(crate) async fn end_logged(
        &self,
        grace: Duration,
        poll: Duration,
        log: &LogSink,
        component: &str,
    ) -> Result<()> {
        let ending = self.end(grace, poll).await?;
        if ending.ended > 0 {
            log.info(
                component,
                format!("ended {} process(es) commands left running", ending.ended),
            );
        }
        if !ending.left.is_empty() {
            log.warn(
                component,
                format!(
                    "left {} process(es) started by a command running: they no longer carry \
                     EVY's mark, or could not be inspected (process ids {:?})",
                    ending.left.len(),
                    ending.left
                ),
            );
        }
        Ok(())
    }
}

/// Sends `signal` to process `pid`.
#[expect(unsafe_code, reason = "libc::kill FFI call")]
fn signal_process(pid: u32, signal: i32) {
    if let Ok(pid) = libc::pid_t::try_from(pid)
        && pid > 0
    {
        // SAFETY: `kill` signals one process; no memory is involved.
        unsafe { libc::kill(pid, signal) };
    }
}

/// This user's processes that carry `mark`, and the children of those that carry none.
#[expect(unsafe_code, reason = "libc::getuid FFI call")]
fn scan(mark: &Mark) -> Scan {
    let Ok(mut system) = System::new() else {
        return Scan::default();
    };
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .without_tasks()
            .with_user(UpdateKind::Always)
            .with_environ(UpdateKind::Always),
    );
    // SAFETY: `getuid` reads this process's user id; it cannot fail.
    let me = unsafe { libc::getuid() };
    let own = std::process::id();
    let mut scan = Scan::default();
    let mut others: Vec<(u32, Option<u32>)> = Vec::new();
    for (pid, process) in system.processes() {
        let pid = pid.as_u32();
        // A zombie has already ended: it only waits for its parent to collect its status.
        if pid == own
            || process.user_id().map(|uid| **uid) != Some(me)
            || process.status() == sysinfo::ProcessStatus::Zombie
        {
            continue;
        }
        let in_environment = process.environ().contains(&mark.entry);
        if in_environment || holds_file(pid, mark) == Some(true) {
            scan.marked.insert(pid, process.start_time());
        } else {
            others.push((pid, process.parent().map(Pid::as_u32)));
        }
    }
    scan.unmarked_children = others
        .into_iter()
        .filter(|(_, parent)| parent.is_some_and(|p| scan.marked.contains_key(&p)))
        .map(|(pid, _)| pid)
        .collect();
    scan
}

/// `struct proc_fileinfo` of `<sys/proc_info.h>`.
#[cfg(target_os = "macos")]
#[repr(C)]
struct ProcFileInfo {
    fi_openflags: u32,
    fi_status: u32,
    fi_offset: libc::off_t,
    fi_type: i32,
    fi_guardflags: u32,
}

/// `struct vnode_fdinfo` of `<sys/proc_info.h>` (`PROC_PIDFDVNODEINFO`).
#[cfg(target_os = "macos")]
#[repr(C)]
struct VnodeFdInfo {
    pfi: ProcFileInfo,
    pvi: libc::vnode_info,
}

/// Whether process `pid` has the mark file open; `None` if EVY cannot look.
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "proc_pidinfo and proc_pidfdinfo FFI calls")]
fn holds_file(pid: u32, mark: &Mark) -> Option<bool> {
    use std::mem::size_of;
    let pid = libc::c_int::try_from(pid).ok()?;
    // SAFETY: a null buffer asks only for the size the list needs.
    let needed =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    let needed = usize::try_from(needed).ok().filter(|n| *n > 0)?;
    // Room for descriptors opened since.
    let count = needed / size_of::<libc::proc_fdinfo>() + 32;
    let mut fds = vec![
        libc::proc_fdinfo {
            proc_fd: 0,
            proc_fdtype: 0
        };
        count
    ];
    let bytes = libc::c_int::try_from(count * size_of::<libc::proc_fdinfo>()).ok()?;
    // SAFETY: the buffer holds `bytes` bytes of `proc_fdinfo`.
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            fds.as_mut_ptr().cast(),
            bytes,
        )
    };
    let got = usize::try_from(got).ok().filter(|n| *n > 0)?;
    let size = size_of::<VnodeFdInfo>();
    let wanted = libc::c_int::try_from(size).ok()?;
    for fd in &fds[..got / size_of::<libc::proc_fdinfo>()] {
        if fd.proc_fdtype != libc::PROX_FDTYPE_VNODE as u32 {
            continue;
        }
        // SAFETY: `VnodeFdInfo` is plain data; all zeroes is a valid value.
        let mut info: VnodeFdInfo = unsafe { std::mem::zeroed() };
        // SAFETY: the buffer holds `wanted` bytes of `vnode_fdinfo`.
        let filled = unsafe {
            libc::proc_pidfdinfo(pid, fd.proc_fd, mark.flavor, (&raw mut info).cast(), wanted)
        };
        // A descriptor closed since the list was taken fills nothing; a struct of another size
        // than the system's is never filled exactly.
        if filled == wanted {
            let stat = &info.pvi.vi_stat;
            // `st_dev` is 32 bits on macOS; `MetadataExt::dev` widened it.
            if stat.vst_dev == mark.dev as u32 && stat.vst_ino == mark.ino {
                return Some(true);
            }
        }
    }
    Some(false)
}

/// Whether process `pid` has the mark file open; `None` if EVY cannot look.
#[cfg(target_os = "linux")]
fn holds_file(pid: u32, mark: &Mark) -> Option<bool> {
    use std::os::unix::fs::MetadataExt as _;
    let entries = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
    Some(entries.flatten().any(|entry| {
        std::fs::metadata(entry.path())
            .is_ok_and(|meta| meta.dev() == mark.dev && meta.ino() == mark.ino)
    }))
}

/// Whether process `pid` has the mark file open; `None` if EVY cannot look.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn holds_file(_pid: u32, _mark: &Mark) -> Option<bool> {
    None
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
        /// How long a recorded process that shows no command line is read again.
        settle_ms: u64,
        /// How many looks show a process with no command line before it shows one again (fewer
        /// than the settle wait holds).
        unreadable_looks: usize,
        record: String,
        mark: MarkFixture,
        /// How long a marked child sleeps (longer than any test).
        child_sleep_ms: u64,
        /// The file a command script writes the pid of what it leaves running to.
        pid: String,
        /// Leaves a process running and exits.
        background: String,
        /// Leaves a process running that closes the mark file and drops the variable, and waits.
        drops_mark: String,
        /// The test of this binary that a marked child runs.
        marked_child: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct MarkFixture {
        variable: String,
        file: String,
        descriptor: u8,
        macos_file_flavor: i32,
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
        // Nothing recorded: nothing to do.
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

    /// A recorded process whose command line stays unreadable for the whole settle wait is not
    /// taken for the recorded one: it is never signalled, and the record is removed.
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

    /// Only an unreadable command line is read again: a pid that is gone, started at another
    /// time, or runs something else is decided on the first look.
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

    // -----------------------------------------------------------------------------------------
    // What commands leave running
    // -----------------------------------------------------------------------------------------

    fn place(dir: &Path) -> MarkPlace {
        MarkPlace {
            path: dir.join(&F.mark.file),
            variable: F.mark.variable.clone(),
            descriptor: F.mark.descriptor,
            macos_file_flavor: F.mark.macos_file_flavor,
        }
    }

    /// Process `pid` exists.
    #[expect(unsafe_code, reason = "libc::kill FFI call")]
    fn alive(pid: u32) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    fn parent_of(pid: u32) -> Option<u32> {
        let mut system = System::new().ok()?;
        system.refresh_processes(ProcessesToUpdate::Some(&[Pid::from_u32(pid)]), true);
        system
            .process(Pid::from_u32(pid))?
            .parent()
            .map(Pid::as_u32)
    }

    /// Ends what a test left running, whatever happened.
    struct Leftovers(Vec<u32>);

    impl Drop for Leftovers {
        fn drop(&mut self) {
            for &pid in &self.0 {
                signal_process(pid, libc::SIGKILL);
            }
        }
    }

    /// Runs `script` in `dir` as the gate runs a command (with `mark`, when given: its variable
    /// and its prefix), and returns the shell's pid and the pid the script wrote to the pid file.
    async fn run_command(dir: &Path, script: &str, mark: Option<&CommandMark>) -> (u32, u32) {
        let script = script
            .replace("{pid}", &F.pid)
            .replace("{variable}", &F.mark.variable)
            .replace("{descriptor}", &F.mark.descriptor.to_string());
        let text = mark.map_or(String::new(), |m| m.prefix.clone()) + &script;
        let mut command = tokio::process::Command::new(&F.shell);
        command
            .arg("-c")
            .arg(text)
            .current_dir(dir)
            .stderr(std::process::Stdio::null())
            .process_group(0);
        if let Some(mark) = mark {
            command.env(&mark.variable, &mark.value);
        }
        let shell = start_child(command);
        let file = dir.join(&F.pid);
        loop {
            if let Some(pid) = std::fs::read_to_string(&file)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                std::fs::remove_file(&file).unwrap();
                return (shell, pid);
            }
            tokio::time::sleep(poll()).await;
        }
    }

    /// Starts `command`; the child is reaped in the background.
    fn start_child(mut command: tokio::process::Command) -> u32 {
        let mut child = command.spawn().unwrap();
        let pid = child.id().unwrap();
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        pid
    }

    async fn wait_until(mut done: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + grace();
        while !done() {
            assert!(tokio::time::Instant::now() < deadline, "timed out");
            tokio::time::sleep(poll()).await;
        }
    }

    /// A process a command left running outlives the command's shell and is no longer in its
    /// group's reach: the runtime's stop still finds it by the mark and ends it, and leaves an
    /// unmarked process running the same program alone.
    #[tokio::test]
    async fn what_a_command_left_running_ends_with_the_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let place = place(dir.path());
        let mark = place.create().unwrap();
        let (shell, left) = run_command(dir.path(), &F.background, Some(&mark)).await;
        let (_, alike) = run_command(dir.path(), &F.background, None).await;
        let _leftovers = Leftovers(vec![left, alike]);
        // The shell exited: what it left is someone else's child now.
        wait_until(|| !alive(shell) && parent_of(left) != Some(shell)).await;
        assert!(alive(left));

        let ending = place.end(grace(), poll()).await.unwrap();
        assert_eq!(
            ending,
            Ending {
                ended: 1,
                left: vec![]
            }
        );
        // Ended, though its parent may not have collected it yet.
        wait_until(|| !alive(left)).await;
        assert!(alive(alike), "the unmarked look-alike still runs");
        assert!(!place.path.exists());
        // Nothing recorded: nothing to do.
        assert_eq!(place.end(grace(), poll()).await.unwrap(), Ending::default());
    }

    /// A process marked by an earlier launch is not this launch's.
    #[tokio::test]
    async fn a_mark_of_an_earlier_launch_is_not_this_launchs() {
        let dir = tempfile::tempdir().unwrap();
        let place = place(dir.path());
        let earlier = place.create().unwrap();
        let (_, left) = run_command(dir.path(), &F.background, Some(&earlier)).await;
        let _leftovers = Leftovers(vec![left]);
        let now = place.create().unwrap();
        assert_ne!(now.value, earlier.value);
        assert_eq!(place.end(grace(), poll()).await.unwrap(), Ending::default());
        assert!(alive(left));
    }

    /// A process that closed the mark file and dropped the variable carries no mark: it is left
    /// running, and reported.
    #[tokio::test]
    async fn a_process_that_dropped_the_mark_is_left_running_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let place = place(dir.path());
        let mark = place.create().unwrap();
        let (shell, dropped) = run_command(dir.path(), &F.drops_mark, Some(&mark)).await;
        let _leftovers = Leftovers(vec![shell, dropped]);
        let ending = place.end(grace(), poll()).await.unwrap();
        assert_eq!(
            ending,
            Ending {
                ended: 1,
                left: vec![dropped]
            }
        );
        // Ended, though this test may not have collected it yet.
        wait_until(|| !alive(shell)).await;
        assert!(alive(dropped));
    }

    /// Not a check of its own: the marked child [`the_variable_alone_marks_a_process`] starts.
    /// This test binary, unlike the system's own programs, lets other processes read its
    /// environment on macOS.
    #[test]
    #[ignore = "a child of the_variable_alone_marks_a_process"]
    fn marked_child() {
        if std::env::var_os(&F.mark.variable).is_some() {
            std::thread::sleep(Duration::from_millis(F.child_sleep_ms));
        }
    }

    /// A process that closed every inherited descriptor (as Python's `subprocess` does) still
    /// carries the variable, where the system shows it.
    #[tokio::test]
    async fn the_variable_alone_marks_a_process() {
        let dir = tempfile::tempdir().unwrap();
        let place = place(dir.path());
        let mark = place.create().unwrap();
        let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([F.marked_child.as_str(), "--exact", "--ignored", "--quiet"])
            .env(&mark.variable, &mark.value)
            .stdout(std::process::Stdio::null())
            .process_group(0);
        let child = start_child(command);
        let _leftovers = Leftovers(vec![child]);
        let ending = place.end(grace(), poll()).await.unwrap();
        assert_eq!(
            ending,
            Ending {
                ended: 1,
                left: vec![]
            }
        );
        wait_until(|| !alive(child)).await;
    }

    /// A new mark is a new file with a new value; the prefix holds it open on the descriptor.
    #[test]
    fn a_mark_is_new_for_every_launch() {
        use std::os::unix::fs::MetadataExt as _;
        let dir = tempfile::tempdir().unwrap();
        let place = place(dir.path());
        let first = place.create().unwrap();
        let inode = std::fs::metadata(&place.path).unwrap().ino();
        let second = place.create().unwrap();
        assert_ne!(first.value, second.value);
        assert_ne!(std::fs::metadata(&place.path).unwrap().ino(), inode);
        assert_eq!(second.variable, F.mark.variable);
        assert!(
            second
                .prefix
                .starts_with(&format!("exec {}<'", F.mark.descriptor))
        );
        assert_eq!(shell_word("it's"), r"'it'\''s'");
    }
}
