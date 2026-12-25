//! The servers that run from one program: those EVY started, by this host or an earlier one, since
//! they outlive it, and the one a service of the owner keeps running (Homebrew's). A server in the
//! owner's terminal, or of another account, is not among them.

use std::ffi::{OsStr, OsString};
use std::path::Path;

use anyhow::{Context as _, Result};
use rustix::process::{geteuid, getpgid};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::process_group::raw_pid;

/// The process groups of the servers that run from `program` with `args`.
pub(super) fn running_from(program: &Path, args: &[String]) -> Result<Vec<u32>> {
    let reading = || format!("reading {}", program.display());
    let program = program.canonicalize().with_context(reading)?;
    let mut system = System::new().context("listing the processes")?;
    let shown = ProcessRefreshKind::nothing()
        .with_cmd(UpdateKind::Always)
        .with_user(UpdateKind::Always);
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, shown);
    let account = geteuid().as_raw();
    Ok((system.processes().values())
        .filter(|process| process.user_id().is_some_and(|user| **user == account))
        .filter(|process| {
            let command = process.cmd();
            let (before, last) = command.split_at(command.len().saturating_sub(args.len()));
            // A script is named after the shell that runs it. A bare name is one typed in a terminal.
            last.iter()
                .map(OsString::as_os_str)
                .eq(args.iter().map(OsStr::new))
                && before.iter().map(Path::new).any(|word| {
                    word.is_absolute() && word.canonicalize().is_ok_and(|file| file == program)
                })
        })
        .map(|process| process.pid().as_u32())
        .filter(|pid| raw_pid(*pid).is_some_and(|pid| getpgid(Some(pid)) == Ok(pid)))
        .collect())
}
