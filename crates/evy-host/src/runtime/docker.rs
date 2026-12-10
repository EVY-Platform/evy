//! Docker CLI helpers (owner: Task 6). Every call shells out to the located `docker` binary; there
//! is no Docker API client. Unit tests check argument construction; one `#[ignore]` live test
//! builds both runtime images from `runtimes/*/Dockerfile`.
//!
//! Containers and images created by tests use the `evy-` prefix and are removed afterwards
//! (images may stay).

#![allow(unused_variables, dead_code)] // stub: remove when implemented

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::runtime::ProgressSink;

/// A bind mount: `-v <host>:<container>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub host: PathBuf,
    pub container: String,
}

/// Arguments for `docker run`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunSpec {
    /// `--name` (always set: unnamed containers can be orphaned when a client is killed).
    pub name: String,
    pub image: String,
    pub mounts: Vec<Mount>,
    /// `-e KEY=VALUE`.
    pub env: Vec<(String, String)>,
    /// `-w`.
    pub workdir: Option<String>,
    /// Arguments after the image (the entrypoint's arguments).
    pub args: Vec<String>,
}

/// Arguments for `docker exec`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecSpec {
    /// `-i` (keep stdin open; needed for ACP and for scripts piped on stdin).
    pub interactive: bool,
    /// `-w`.
    pub workdir: Option<String>,
    /// `-e KEY=VALUE`.
    pub env: Vec<(String, String)>,
    /// The command and its arguments.
    pub args: Vec<String>,
}

/// Captured result of a finished command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecOutput {
    /// Exit code (`-1` if killed by a signal).
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl ExecOutput {
    pub fn success(&self) -> bool {
        self.code == 0
    }
}

/// The located `docker` binary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Docker {
    bin: PathBuf,
}

impl Docker {
    /// First existing of: `EVY_DOCKER`, every `PATH` entry, `~/.kiri/bin/docker`,
    /// `/usr/local/bin/docker`, `/opt/homebrew/bin/docker`. Error if none (the runtime then shows
    /// `Failed`; the app still opens).
    pub fn locate() -> Result<Docker> {
        todo!("Task 6")
    }

    /// Use a specific binary (tests).
    pub fn with_binary(bin: impl Into<PathBuf>) -> Docker {
        Docker { bin: bin.into() }
    }

    pub fn binary(&self) -> &Path {
        &self.bin
    }

    /// `docker version --format {{.Server.Version}}`.
    pub async fn version(&self) -> Result<String> {
        todo!("Task 6")
    }

    /// `docker image inspect <tag>` succeeds.
    pub async fn image_exists(&self, tag: &str) -> Result<bool> {
        todo!("Task 6")
    }

    /// `docker build -t <tag> -` with `dockerfile` on stdin (no build context). Build output lines
    /// are reported to `progress`; the error carries the tail of the output.
    pub async fn build_from_stdin(
        &self,
        tag: &str,
        dockerfile: &str,
        progress: &ProgressSink,
    ) -> Result<()> {
        todo!("Task 6")
    }

    /// `docker run -d --name <name> [-v ..] [-e ..] [-w ..] <image> [args]` (no `--rm`); returns
    /// the container id.
    pub async fn run_detached(&self, spec: &RunSpec) -> Result<String> {
        todo!("Task 6")
    }

    /// `docker run -i --rm --name <name> [-v ..] [-e ..] [-w ..] <image> [args]` as a command ready
    /// for `AcpConnection::spawn` (stdio not yet configured).
    pub fn run_interactive_command(&self, spec: &RunSpec) -> tokio::process::Command {
        todo!("Task 6")
    }

    /// `docker exec [-i] [-w ..] [-e ..] <container> <args>` as a command (stdio not configured).
    pub fn exec_command(&self, container: &str, spec: &ExecSpec) -> tokio::process::Command {
        todo!("Task 6")
    }

    /// Run `docker exec` to completion, feeding `stdin` if given, and capture its output.
    pub async fn exec_capture(
        &self,
        container: &str,
        spec: &ExecSpec,
        stdin: Option<&[u8]>,
    ) -> Result<ExecOutput> {
        todo!("Task 6")
    }

    /// `docker stop -t <timeout_secs> <name>`. Ok if the container does not exist.
    pub async fn stop(&self, name: &str, timeout_secs: u32) -> Result<()> {
        todo!("Task 6")
    }

    /// `docker rm -f <name>`. Ok if the container does not exist.
    pub async fn rm_force(&self, name: &str) -> Result<()> {
        todo!("Task 6")
    }

    /// Names of all containers (running or not) whose name starts with `prefix`.
    pub async fn ps_names(&self, prefix: &str) -> Result<Vec<String>> {
        todo!("Task 6")
    }
}
