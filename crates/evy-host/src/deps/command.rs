//! A command of an install: a program with exactly the environment it is given, and no input. When it
//! takes too long, or nobody waits for it any more, all it started ends with it.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, BufReader};
use tokio::process::Child;
use tokio::time::{Instant, timeout, timeout_at};

use crate::config::InstallSettings;
use crate::deps::progress::ProgressSink;
use crate::process_group::{
    Killing, Signalled, end_group_now, gone_within, group_alive, new_session,
};

tokio::task_local! {
    static LEFT: Left;
}

/// The commands of some work that still ran after they were ended.
#[derive(Clone, Debug, Default)]
pub(crate) struct Left(Arc<Mutex<Vec<(u32, String)>>>);

impl Left {
    /// `work`, whose commands are noted here when nobody waits for them any more and they cannot be ended.
    pub(crate) fn watch<T>(&self, work: impl Future<Output = T>) -> impl Future<Output = T> {
        LEFT.scope(self.clone(), work)
    }

    /// Those that still run, each with its process id.
    pub(crate) fn running(&self) -> Vec<String> {
        let left = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        (left.iter().filter(|(group, _)| group_alive(*group)))
            .map(|(group, program)| format!("{program} ({group})"))
            .collect()
    }

    /// Notes `group` for the work it belongs to. Work that nobody can stop has no such list.
    fn note(group: u32, program: &str) {
        if let Ok(left) = LEFT.try_with(Left::clone) {
            let mut left = left.0.lock().unwrap_or_else(PoisonError::into_inner);
            left.push((group, program.to_owned()));
        }
    }
}

/// Runs `argv` to its end within the time of one install step. Its failure ends with its last lines.
pub(crate) async fn run(
    settings: &InstallSettings,
    argv: &[String],
    cwd: &Path,
    env: &[(OsString, OsString)],
) -> Result<()> {
    let ended = output(settings, argv, cwd, env, settings.step_timeout).await?;
    succeeded(settings, argv, &ended)
}

/// The steps that a command prints as it comes to them, each on a line of its own after `mark`.
#[derive(Debug)]
pub(crate) struct Told<'a> {
    mark: &'a str,
    progress: &'a ProgressSink,
    /// What came of the line that has not ended.
    line: Vec<u8>,
    last: Option<String>,
}

impl<'a> Told<'a> {
    pub(crate) fn new(mark: &'a str, progress: &'a ProgressSink) -> Told<'a> {
        Told {
            mark,
            progress,
            line: Vec::new(),
            last: None,
        }
    }

    /// The step it was at when it ended.
    pub(crate) fn last(self) -> Option<String> {
        self.last
    }

    /// Takes the next of what it printed. Of a line only the first `longest` bytes count.
    fn hear(&mut self, printed: &[u8], longest: usize) {
        for part in printed.split_inclusive(|byte| *byte == b'\n') {
            let room = longest.saturating_sub(self.line.len());
            self.line.extend_from_slice(&part[..part.len().min(room)]);
            if part.ends_with(b"\n") {
                let line = std::mem::take(&mut self.line);
                if let Some(step) = self.step(&String::from_utf8_lossy(&line)) {
                    self.progress.report(step.as_str());
                    self.last = Some(step);
                }
            }
        }
    }

    /// The step `line` tells, as a status line goes on with it: "→ Checking out main (attempt 1 of 2)" is
    /// "checking out main".
    fn step(&self, line: &str) -> Option<String> {
        let said = line.trim().strip_prefix(self.mark)?;
        let said = said.split_once(" (").map_or(said, |(step, _)| step);
        let mut letters = said.trim().chars().filter(|c| !c.is_control());
        let first = letters.next()?;
        Some(first.to_lowercase().chain(letters).collect())
    }
}

/// [`run`], which shows the steps the command tells meanwhile.
pub(crate) async fn run_told(
    settings: &InstallSettings,
    argv: &[String],
    cwd: &Path,
    env: &[(OsString, OsString)],
    told: &mut Told<'_>,
) -> Result<()> {
    let limit = settings.step_timeout;
    let longest = settings.output_max_bytes;
    let hear = |printed: &[u8]| told.hear(printed, longest);
    let ended = output_heard(settings, argv, cwd, env, limit, hear).await?;
    succeeded(settings, argv, &ended)
}

pub(crate) fn succeeded(settings: &InstallSettings, argv: &[String], ended: &Output) -> Result<()> {
    if !ended.status.success() {
        let text = said(ended);
        let lines: Vec<&str> = text.lines().collect();
        let tail = lines[lines.len().saturating_sub(settings.output_tail_lines)..].join("\n");
        bail!("{} failed ({}):\n{tail}", argv.join(" "), ended.status);
    }
    Ok(())
}

pub(crate) fn said(ended: &Output) -> String {
    let mut text = String::from_utf8_lossy(&ended.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&ended.stderr));
    text
}

/// Runs `argv` with exactly `env` and returns the end of its output. The command runs in its own
/// session, so it cannot ask on a terminal, and its whole process group is killed if it takes longer
/// than `limit`. Only a command that runs as root by then is waited for longer: EVY cannot end it, so
/// it bounds itself, and nothing else may start before it is done.
pub(crate) async fn output(
    settings: &InstallSettings,
    argv: &[String],
    cwd: &Path,
    env: &[(OsString, OsString)],
    limit: Duration,
) -> Result<Output> {
    output_heard(settings, argv, cwd, env, limit, |_| ()).await
}

/// [`output`], of which `hear` gets all that goes to the standard output as it comes.
async fn output_heard(
    settings: &InstallSettings,
    argv: &[String],
    cwd: &Path,
    env: &[(OsString, OsString)],
    limit: Duration,
    hear: impl FnMut(&[u8]),
) -> Result<Output> {
    let mut running = Running::start(settings, argv, cwd, env)?;
    let kept = settings.output_max_bytes;
    let stdout = running.child.stdout.take().context("no output")?;
    let stdout = read_end(stdout, kept, hear);
    let stderr = read_end(
        running.child.stderr.take().context("no error output")?,
        kept,
        |_| (),
    );
    let ended = {
        let (child, killing) = (&mut running.child, &mut running.killing);
        // What it started can hold its output open after it ended.
        let waited_for = AtomicBool::new(false);
        let status = async {
            let status = child.wait().await;
            waited_for.store(true, Ordering::Relaxed);
            status
        };
        let ended = async { tokio::try_join!(status, stdout, stderr) };
        tokio::pin!(ended);
        if let Ok(ended) = timeout(limit, &mut ended).await {
            Some(ended)
        } else {
            if waited_for.load(Ordering::Relaxed) {
                killing.leader_waited_for();
            }
            let refused = killing.look() == Signalled::Refused;
            if refused { Some(ended.await) } else { None }
        }
    };
    let Some(ended) = ended else {
        let late = format!("{} took longer than {limit:?}", argv.join(" "));
        running.end().await.context(late.clone())?;
        bail!(late);
    };
    let (status, stdout, stderr) = ended.with_context(|| format!("running {}", argv.join(" ")))?;
    running.over = true;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// What `wanted` takes from the first line `argv` prints that has it. It is an error when the command
/// fails or ends without that line. After the line the command gets `check_settle` to end, and is then killed.
// WORKAROUND(docs/upstream/hermes-version-goes-online.md): Hermes prints its version and folder at
// once, but ends only after it has looked online for a newer version.
pub(crate) async fn printed_line(
    settings: &InstallSettings,
    argv: &[String],
    cwd: &Path,
    env: &[(OsString, OsString)],
    wanted: impl Fn(&str) -> Option<&str>,
) -> Result<String> {
    let mut running = Running::start(settings, argv, cwd, env)?;
    let kept = settings.output_max_bytes;
    let mut lines = BufReader::new(running.child.stdout.take().context("no output")?);
    let errors = running.child.stderr.take().context("no error output")?;
    // Read meanwhile, or a command that says much there would wait forever.
    let errors = tokio::spawn(read_end(errors, kept, |_| ()));
    let mut deadline = Instant::now() + settings.check_timeout;
    let mut found = None;
    let mut stdout = Vec::new();
    let ended = loop {
        let line = match timeout_at(deadline, next_line(&mut lines, kept)).await {
            Ok(line) => line.with_context(|| format!("running {}", argv.join(" ")))?,
            Err(_) => break None,
        };
        if line.is_empty() {
            let end = async { anyhow::Ok((running.child.wait().await?, errors.await??)) };
            break timeout_at(deadline, end).await.ok();
        }
        keep_end(&mut stdout, &line, kept);
        if found.is_none()
            && let Some(text) = wanted(String::from_utf8_lossy(&line).trim_end())
        {
            found = Some(text.to_owned());
            deadline = Instant::now() + settings.check_settle;
        }
    };
    if let Some(ended) = ended {
        let (status, stderr) = ended?;
        running.over = true;
        let ended = Output {
            status,
            stdout,
            stderr,
        };
        succeeded(settings, argv, &ended)?;
        return found.with_context(|| format!("it printed only {:?}", said(&ended).trim()));
    }
    running.end().await?;
    found.with_context(|| {
        let limit = settings.check_timeout;
        format!("{} took longer than {limit:?}", argv.join(" "))
    })
}

/// The next line with its end, and nothing at the end of `lines`.
async fn next_line(lines: &mut (impl AsyncBufRead + Unpin), longest: usize) -> Result<Vec<u8>> {
    let mut line = Vec::new();
    let limit = u64::try_from(longest)?;
    lines.take(limit).read_until(b'\n', &mut line).await?;
    ensure!(
        line.len() < longest || line.ends_with(b"\n"),
        "it printed a line of more than {longest} bytes"
    );
    Ok(line)
}

/// Reads `from` to its end and keeps its last `kept` bytes. `hear` gets all of them.
async fn read_end(
    mut from: impl AsyncRead + Unpin,
    kept: usize,
    mut hear: impl FnMut(&[u8]),
) -> std::io::Result<Vec<u8>> {
    let mut end = Vec::new();
    let mut chunk = Vec::with_capacity(kept);
    while from.read_buf(&mut chunk).await? > 0 {
        hear(&chunk);
        keep_end(&mut end, &chunk, kept);
        chunk.clear();
    }
    Ok(end)
}

fn keep_end(end: &mut Vec<u8>, more: &[u8], kept: usize) {
    end.extend_from_slice(more);
    end.drain(..end.len().saturating_sub(kept));
}

/// A command and all it started. Dropped before it is `over`, it is ended first: what is dropped after
/// it (the lock of the installs) stays held until nothing it started can change a file any more.
struct Running {
    child: Child,
    group: u32,
    killing: Killing,
    /// Its file name.
    program: String,
    over: bool,
    limit: Duration,
    poll: Duration,
}

impl Running {
    fn start(
        settings: &InstallSettings,
        argv: &[String],
        cwd: &Path,
        env: &[(OsString, OsString)],
    ) -> Result<Running> {
        let (program, args) = argv.split_first().context("an empty command")?;
        let mut command = tokio::process::Command::new(program);
        command
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        new_session(&mut command);
        let child = (command.spawn()).with_context(|| format!("starting {program}"))?;
        let group = child.id().context("it has no process id")?;
        Ok(Running {
            group,
            killing: Killing::of(group),
            child,
            program: (Path::new(program).file_name()).map_or_else(
                || program.clone(),
                |name| name.to_string_lossy().into_owned(),
            ),
            over: false,
            limit: settings.cleanup_timeout,
            poll: settings.cleanup_poll,
        })
    }

    /// Kills what runs of it, and says what was left to end.
    fn kill(&mut self) -> Signalled {
        // An ended process counts until it is waited for.
        let waited_for = matches!(self.child.try_wait(), Ok(Some(_)));
        if waited_for {
            self.killing.leader_waited_for();
        }
        match self.killing.look() {
            Signalled::Gone if !waited_for => Signalled::Sent,
            left => left,
        }
    }

    async fn end(mut self) -> Result<()> {
        let (limit, poll) = (self.limit, self.poll);
        let mut left = Signalled::Sent;
        let look = || {
            left = self.kill();
            left == Signalled::Gone
        };
        gone_within(limit, poll, look).await;
        // Another wait for it would end no better.
        self.over = true;
        match left {
            Signalled::Gone => Ok(()),
            Signalled::Sent => bail!("what it started still runs"),
            Signalled::Refused => bail!("what it started still runs, and is not EVY's to end"),
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.over {
            return;
        }
        let (limit, poll) = (self.limit, self.poll);
        if end_group_now(|| self.kill(), limit, poll) != Signalled::Gone {
            Left::note(self.group, &self.program);
        }
    }
}

#[cfg(test)]
mod tests;
