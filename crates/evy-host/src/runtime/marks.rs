//! What commands leave running. A command EVY allows may leave processes behind (a
//! server started with `&`, Hermes' background option). They keep running while the runtime
//! runs, and end when it stops: on a switch, when EVY quits, and at cleanup after a crash. Each
//! launch writes a fresh mark file next to the runtime's process record ([`MarkPlace`]). A Pi
//! command gets two signs of it from Pi's `shellCommandPrefix` setting (`runtime::commands`), a
//! Hermes command only the first, from the launch environment. Every process the command starts
//! inherits them, whatever group or parent it ends up with:
//!
//! - an environment variable holding the mark's value. macOS does not show the environment of
//!   its own system programs (`sleep`, `sh`) to other processes, so one of those that a Hermes
//!   command orphaned may survive a stop;
//! - the mark file held open on a fixed descriptor (the command's shell opens it first). Open
//!   files are visible for every process of the same user, on macOS through `proc_pidinfo`, on
//!   Linux through `/proc/<pid>/fd`. A file that is still open keeps its inode, so the file of an
//!   earlier launch can never be mistaken for this one's.
//!
//! A stop ends the processes of this user that carry either sign, and no other. A process whose
//! parent carries a sign but that carries none itself (it closed the file and dropped the
//! variable, or EVY cannot inspect it) is left running and logged once, without its command line.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use rustix::process::{Signal, getuid, kill_process};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::log::LogSink;
use crate::runtime::files::{path_text, write_atomic};
use crate::runtime::process::{LeftRunning, raw_pid, remove_record};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkPlace {
    /// The mark file, next to the runtime's process record.
    pub path: PathBuf,
    /// The variable a command's environment carries the mark's value in.
    pub variable: String,
}

/// The descriptor a command's shell holds the mark file open on (0–9: every shell takes it).
const MARK_DESCRIPTOR: u8 = 9;

/// `PROC_PIDFDVNODEINFO` of `<sys/proc_info.h>`: the `proc_pidfdinfo` flavor that describes an
/// open file (the `libc` crate does not name it).
#[cfg(target_os = "macos")]
const PROC_PIDFDVNODEINFO: i32 = 1;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CommandMark {
    /// Set to `value` in every command's environment.
    pub variable: String,
    pub value: String,
    /// Shell text that opens the mark file on the descriptor and reads it there: the command does
    /// not run unless the file holds exactly this launch's value (`read` fails at the end of a
    /// file with no newline).
    pub prefix: String,
}

impl fmt::Debug for CommandMark {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommandMark")
            .field("variable", &self.variable)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct Mark {
    /// `<variable>=<value>`, as an environment lists it.
    entry: OsString,
    dev: u64,
    ino: u64,
}

#[derive(Debug, Default)]
struct Scan {
    /// The pid and start time of each marked process.
    marked: BTreeMap<u32, u64>,
    /// Children of a marked process that carry no sign of the mark, or that EVY cannot inspect.
    unmarked_children: BTreeSet<u32>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Ending {
    pub ended: usize,
    /// Processes started from a marked one that carry no sign of the mark (or cannot be
    /// inspected): left running.
    pub left: Vec<u32>,
}

/// `text` as one word of a POSIX shell command.
pub(crate) fn shell_word(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

impl MarkPlace {
    /// Writes a fresh mark for a new launch (a new file, so a new inode) and returns how a
    /// command carries it. The value is unique to this data folder and this launch.
    pub(crate) fn create(&self) -> Result<CommandMark> {
        let value = crate::record::secret();
        let path = path_text(&self.path)?;
        write_atomic(&self.path, value.as_bytes())?;
        Ok(CommandMark {
            variable: self.variable.clone(),
            prefix: format!(
                "exec {descriptor}<{file} || exit 126\n\
                 ! IFS= read -r {variable} <&{descriptor} && [ \"${variable}\" = {value} ] || exit 126\n",
                descriptor = MARK_DESCRIPTOR,
                file = shell_word(path),
                variable = self.variable,
                value = shell_word(&value),
            ),
            value,
        })
    }

    fn recorded(&self) -> Option<Mark> {
        use std::os::unix::fs::MetadataExt as _;
        let file = std::fs::File::open(&self.path).ok()?;
        let meta = file.metadata().ok()?;
        let mut value = String::new();
        std::io::Read::read_to_string(&mut &file, &mut value).ok()?;
        let mut entry = OsString::from(&self.variable);
        entry.push("=");
        entry.push(value);
        Some(Mark {
            entry,
            dev: meta.dev(),
            ino: meta.ino(),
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
        for (signal, wait) in [(Signal::TERM, grace), (Signal::KILL, grace)] {
            let deadline = tokio::time::Instant::now() + wait;
            while !now.marked.is_empty() && tokio::time::Instant::now() < deadline {
                for (&pid, &start) in &now.marked {
                    // SIGTERM once to each; SIGKILL until it is gone. One started meanwhile gets
                    // the same.
                    if signalled.insert((pid, start)) || signal == Signal::KILL {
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
    /// their pid alone, in one warning, and returned.
    pub(crate) async fn end_logged(
        &self,
        grace: Duration,
        poll: Duration,
        log: &LogSink,
        component: &str,
    ) -> Result<LeftRunning> {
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
        Ok(LeftRunning(ending.left))
    }
}

fn signal_process(pid: u32, signal: Signal) {
    if let Some(pid) = raw_pid(pid) {
        // One that ended meanwhile needs no signal; the next scan shows what is left.
        let _ = kill_process(pid, signal);
    }
}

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
    let me = getuid().as_raw();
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
            libc::proc_pidfdinfo(
                pid,
                fd.proc_fd,
                PROC_PIDFDVNODEINFO,
                (&raw mut info).cast(),
                wanted,
            )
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
    use std::path::Path;
    use std::sync::LazyLock;

    use evy_test_support::processes::alive;
    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        shell: String,
        grace_ms: u64,
        poll_ms: u64,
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
    }

    static F: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../../config/fixtures/host/marks.json"))
            .expect("marks fixture")
    });

    fn grace() -> Duration {
        Duration::from_millis(F.grace_ms)
    }

    fn poll() -> Duration {
        Duration::from_millis(F.poll_ms)
    }

    fn place(dir: &Path) -> MarkPlace {
        MarkPlace {
            path: dir.join(&F.mark.file),
            variable: F.mark.variable.clone(),
        }
    }

    fn parent_of(pid: u32) -> Option<u32> {
        let mut system = System::new().ok()?;
        system.refresh_processes(ProcessesToUpdate::Some(&[Pid::from_u32(pid)]), true);
        system
            .process(Pid::from_u32(pid))?
            .parent()
            .map(Pid::as_u32)
    }

    struct Leftovers(Vec<u32>);

    impl Drop for Leftovers {
        fn drop(&mut self) {
            for &pid in &self.0 {
                signal_process(pid, Signal::KILL);
            }
        }
    }

    /// Runs `script` in `dir` as a runtime runs a command (with `mark`, when given: its variable
    /// and its prefix), and returns the shell's pid and the pid the script wrote to the pid file.
    async fn run_command(dir: &Path, script: &str, mark: Option<&CommandMark>) -> (u32, u32) {
        let script = script
            .replace("{pid}", &F.pid)
            .replace("{variable}", &F.mark.variable)
            .replace("{descriptor}", &MARK_DESCRIPTOR.to_string());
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
        assert_eq!(place.end(grace(), poll()).await.unwrap(), Ending::default());
    }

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

    #[tokio::test]
    async fn a_process_that_dropped_the_mark_is_left_running_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let place = place(dir.path());
        let mark = place.create().unwrap();
        let (shell, dropped) = run_command(dir.path(), &F.drops_mark, Some(&mark)).await;
        let _leftovers = Leftovers(vec![shell, dropped]);
        let left = (place.end_logged(grace(), poll(), &LogSink::discard(), "test"))
            .await
            .unwrap();
        assert_eq!(left, LeftRunning(vec![dropped]));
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

    #[test]
    fn the_mark_debug_hides_its_value() {
        let dir = tempfile::tempdir().unwrap();
        let mark = place(dir.path()).create().unwrap();
        let debug = format!("{mark:?}");
        assert!(debug.contains(&mark.variable), "{debug}");
        assert!(!debug.contains(&mark.value), "{debug}");
        assert!(!debug.contains("exec "), "{debug}");
    }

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
                .starts_with(&format!("exec {MARK_DESCRIPTOR}<'"))
        );
        assert_eq!(shell_word("it's"), r"'it'\''s'");
    }
}
