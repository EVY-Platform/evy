//! A command of an install: a program with exactly the environment it is given, and no input.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::process::Child;
use tokio::time::{Instant, timeout_at};

use crate::config::InstallSettings;
use crate::process_group::{new_session, signal_group};

/// Runs `argv` to its end within the time of one install step. Its failure ends with its last lines.
pub(crate) async fn run(
    settings: &InstallSettings,
    argv: &[String],
    cwd: &Path,
    env: &[(OsString, OsString)],
) -> Result<()> {
    let ended = output(argv, cwd, env, settings.step_timeout).await?;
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

/// Runs `argv` with exactly `env` and returns its output. The command runs in its own session,
/// so it cannot ask on a terminal, and its whole process group is killed if it takes longer than
/// `timeout`.
pub(crate) async fn output(
    argv: &[String],
    cwd: &Path,
    env: &[(OsString, OsString)],
    timeout: Duration,
) -> Result<Output> {
    let child = spawn(argv, cwd, env)?;
    let group = child.id();
    if let Ok(output) = tokio::time::timeout(timeout, child.wait_with_output()).await {
        output.with_context(|| format!("running {}", argv.join(" ")))
    } else {
        kill(group);
        bail!("{} took longer than {timeout:?}", argv.join(" "))
    }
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
    let mut child = spawn(argv, cwd, env)?;
    let group = child.id();
    let mut lines = BufReader::new(child.stdout.take().context("no output")?);
    let mut errors = child.stderr.take().context("no error output")?;
    // Read meanwhile, or a command that says much there would wait forever.
    let errors = tokio::spawn(async move {
        let mut text = Vec::new();
        errors.read_to_end(&mut text).await.map(|_| text)
    });
    let mut deadline = Instant::now() + settings.check_timeout;
    let mut found = None;
    let mut stdout = Vec::new();
    let ended = loop {
        let start = stdout.len();
        match timeout_at(deadline, lines.read_until(b'\n', &mut stdout)).await {
            Ok(Ok(0)) => {
                let end = async { anyhow::Ok((child.wait().await?, errors.await??)) };
                break timeout_at(deadline, end).await.ok();
            }
            Ok(read) => read.with_context(|| format!("running {}", argv.join(" ")))?,
            Err(_) => break None,
        };
        let line = String::from_utf8_lossy(&stdout[start..]);
        if found.is_none()
            && let Some(text) = wanted(line.trim_end())
        {
            found = Some(text.to_owned());
            deadline = Instant::now() + settings.check_settle;
        }
    };
    if let Some(ended) = ended {
        let (status, stderr) = ended?;
        let ended = Output {
            status,
            stdout,
            stderr,
        };
        succeeded(settings, argv, &ended)?;
        return found.with_context(|| format!("it printed only {:?}", said(&ended).trim()));
    }
    kill(group);
    child.wait().await?;
    found.with_context(|| {
        let limit = settings.check_timeout;
        format!("{} took longer than {limit:?}", argv.join(" "))
    })
}

fn kill(group: Option<u32>) {
    if let Some(group) = group {
        signal_group(group, rustix::process::Signal::KILL);
    }
}

fn spawn(argv: &[String], cwd: &Path, env: &[(OsString, OsString)]) -> Result<Child> {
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
    command
        .spawn()
        .with_context(|| format!("starting {program}"))
}
