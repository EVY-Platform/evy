//! A command of an install: a program with exactly the environment it is given, and no input.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};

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
    let child = command
        .spawn()
        .with_context(|| format!("starting {program}"))?;
    let group = child.id();
    if let Ok(output) = tokio::time::timeout(timeout, child.wait_with_output()).await {
        output.with_context(|| format!("running {program}"))
    } else {
        if let Some(group) = group {
            signal_group(group, rustix::process::Signal::KILL);
        }
        bail!("{} took longer than {timeout:?}", argv.join(" "))
    }
}
