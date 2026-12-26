//! A command of an install: a program with exactly the environment it is given, and no input. When it
//! takes too long, or nobody waits for it any more, all it started ends with it.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, BufReader};
use tokio::process::Child;
use tokio::time::{Instant, timeout, timeout_at};

use crate::config::InstallSettings;
use crate::process_group::{Signalled, group_alive, new_session, signal_group};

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
    let mut running = Running::start(settings, argv, cwd, env)?;
    let kept = settings.output_max_bytes;
    let stdout = read_end(running.child.stdout.take().context("no output")?, kept);
    let stderr = read_end(
        running.child.stderr.take().context("no error output")?,
        kept,
    );
    let ended = {
        let child = &mut running.child;
        let ended = async { tokio::try_join!(child.wait(), stdout, stderr) };
        tokio::pin!(ended);
        match timeout(limit, &mut ended).await {
            Ok(ended) => Some(ended),
            Err(_)
                if signal_group(running.group, rustix::process::Signal::KILL)
                    == Signalled::Refused =>
            {
                Some(ended.await)
            }
            Err(_) => None,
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
    let errors = tokio::spawn(read_end(errors, kept));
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

/// Reads `from` to its end and keeps its last `kept` bytes.
async fn read_end(mut from: impl AsyncRead + Unpin, kept: usize) -> std::io::Result<Vec<u8>> {
    let mut end = Vec::new();
    let mut chunk = Vec::with_capacity(kept);
    while from.read_buf(&mut chunk).await? > 0 {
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
        Ok(Running {
            group: child.id().context("it has no process id")?,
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

    /// Ends what runs of it, and says what was left to end. A process that is just being started can miss
    /// the signal, so this is to be asked again until nothing is.
    fn kill(&mut self) -> Result<Signalled> {
        // An ended process counts until it is waited for.
        let waited_for = self.child.try_wait()?.is_some();
        Ok(
            match signal_group(self.group, rustix::process::Signal::KILL) {
                Signalled::Gone if !waited_for => Signalled::Sent,
                signalled => signalled,
            },
        )
    }

    async fn end(mut self) -> Result<()> {
        let limit = self.limit;
        let mut refused = false;
        let gone = async {
            let mut looks = tokio::time::interval(self.poll);
            loop {
                looks.tick().await;
                match self.kill()? {
                    Signalled::Gone => return anyhow::Ok(()),
                    signalled => refused = signalled == Signalled::Refused,
                }
            }
        };
        let ended = timeout(limit, gone).await;
        // Another wait for it would end no better.
        self.over = true;
        ended.with_context(|| {
            let why = if refused {
                ", and is not EVY's to end"
            } else {
                ""
            };
            format!("what it started still runs{why}")
        })?
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.over {
            return;
        }
        let deadline = std::time::Instant::now() + self.limit;
        // Something of it was EVY's to end. A command that already runs as root is not: it ends by its own
        // limits and holds a lock of its own.
        let mut ours = false;
        let mut refused = false;
        while std::time::Instant::now() < deadline {
            match self.kill() {
                Ok(Signalled::Gone) => return,
                Ok(Signalled::Sent) => ours = true,
                // An ended process is refused too, until it was waited for.
                Ok(Signalled::Refused) if ours || !refused => refused = true,
                Ok(Signalled::Refused) | Err(_) => break,
            }
            #[expect(
                clippy::disallowed_methods,
                reason = "a drop cannot await, and only a look says that a process group is empty"
            )]
            std::thread::sleep(self.poll);
        }
        if group_alive(self.group) {
            Left::note(self.group, &self.program);
        }
    }
}

#[cfg(test)]
mod tests;
