//! Docker CLI helpers (owner: Task 6). Every call shells out to the located `docker` binary; there
//! is no Docker API client. Unit tests check argument construction; one `#[ignore]` live test
//! builds both runtime images from `runtimes/*/Dockerfile`.
//!
//! Containers and images created by tests use the `evy-` prefix and are removed afterwards
//! (images may stay).
//!
//! Behaviour worth knowing (verified against Kiri, Docker server 27.5.1, CLI 29.9):
//!
//! - `docker rm -f` of a missing container exits 0 on this CLI; `docker stop` of a missing
//!   container exits 1 with "No such container". [`Docker::stop`] and [`Docker::rm_force`] both
//!   treat "No such container" as success, so either is safe to call blindly.
//! - [`Docker::exec_capture`] returns `Ok` for any exit code of the command inside the container;
//!   check [`ExecOutput::success`] or use [`ExecOutput::check`]. `docker exec` itself exits 1 when
//!   the container does not exist or is not running, 126 when the command cannot be executed and
//!   127 when it is not found.
//! - Killing a `docker exec` or `docker run -i` *client* does not stop what runs in the container.
//!   Always name containers and `rm_force` them before start and on shutdown.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::config::{DockerCli, DockerNetwork, DockerSettings};
use crate::runtime::ProgressSink;

/// A bind mount: `--mount type=bind,source=<host>,target=<container>[,readonly]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub host: PathBuf,
    pub container: String,
    /// `readonly`: nothing in the container can change the mounted files (a runtime's gate).
    pub read_only: bool,
}

impl Mount {
    pub fn new(host: impl Into<PathBuf>, container: impl Into<String>) -> Self {
        Mount {
            host: host.into(),
            container: container.into(),
            read_only: false,
        }
    }

    /// A mount the container can only read.
    pub fn read_only(host: impl Into<PathBuf>, container: impl Into<String>) -> Self {
        Mount {
            read_only: true,
            ..Mount::new(host, container)
        }
    }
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
    /// `-u` (`user`, `uid` or `uid:gid`). `None` keeps the image's `USER`, or on the host network
    /// runs as this process (see [`run_args`]).
    pub user: Option<String>,
    /// `--entrypoint` (one executable; replaces the image's `ENTRYPOINT` and drops its `CMD`).
    /// Its arguments go in `args`.
    pub entrypoint: Option<String>,
    /// Arguments after the image (the entrypoint's arguments; replace the image's `CMD`).
    pub args: Vec<String>,
}

/// Arguments for `docker exec`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecSpec {
    /// `-i` (keep stdin open; needed for ACP and for scripts piped on stdin).
    /// [`Docker::exec_capture`] adds it by itself when it is given stdin bytes.
    pub interactive: bool,
    /// `-w`.
    pub workdir: Option<String>,
    /// `-e KEY=VALUE`.
    pub env: Vec<(String, String)>,
    /// `-u` (`user`, `uid` or `uid:gid`). `None` keeps the container's user, the one
    /// `docker run` gave it.
    pub user: Option<String>,
    /// [`Docker::exec_capture`] only: kill the `docker exec` client and fail after this long.
    /// `None` waits indefinitely. The process inside the container is *not* killed.
    pub timeout: Option<Duration>,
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

    /// `Ok(self)` on exit 0, otherwise an error naming `what`, the exit code and the output.
    pub fn check(self, what: &str) -> Result<Self> {
        if self.success() {
            Ok(self)
        } else {
            bail!("{what} failed (exit {}): {}", self.code, self.detail())
        }
    }

    /// stderr if it says anything, else stdout, trimmed.
    fn detail(&self) -> &str {
        let err = self.stderr.trim();
        if err.is_empty() {
            self.stdout.trim()
        } else {
            err
        }
    }

    fn mentions(&self, needle: &str) -> bool {
        let needle = needle.to_ascii_lowercase();
        self.stderr.to_ascii_lowercase().contains(&needle)
            || self.stdout.to_ascii_lowercase().contains(&needle)
    }
}

/// The located `docker` binary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Docker {
    bin: PathBuf,
    cli: DockerCli,
    network: DockerNetwork,
}

impl Docker {
    /// The first executable of [`DockerSettings::binary_candidates`]. Error if none (the runtime
    /// then shows `Failed`; the app still opens).
    pub fn locate(settings: &DockerSettings) -> Result<Docker> {
        let candidates = settings.binary_candidates();
        pick_executable(candidates)
            .map(|bin| Docker::with_binary(bin, settings))
            .ok_or_else(|| {
                let looked: Vec<String> =
                    candidates.iter().map(|p| p.display().to_string()).collect();
                anyhow!(
                    "Docker is not installed (looked at {}; set EVY_DOCKER to its path)",
                    looked.join(", ")
                )
            })
    }

    /// Use a specific binary.
    pub fn with_binary(bin: impl Into<PathBuf>, settings: &DockerSettings) -> Docker {
        Docker {
            bin: bin.into(),
            cli: settings.cli().clone(),
            network: settings.network(),
        }
    }

    pub fn binary(&self) -> &Path {
        &self.bin
    }

    /// `docker version --format {{.Server.Version}}`. Fails when the daemon is not reachable.
    pub async fn version(&self) -> Result<String> {
        let args = os_args(["version", "--format", "{{.Server.Version}}"]);
        let out = self.capture(&args, None, None).await?;
        let out = out.check(&self.describe(&args))?;
        let version = out.stdout.trim();
        if version.is_empty() {
            bail!("`docker version` printed no server version");
        }
        Ok(version.to_string())
    }

    /// `docker image inspect <tag>` succeeds. `Ok(false)` only for "No such image"; any other
    /// failure (daemon down, …) is an error.
    pub async fn image_exists(&self, tag: &str) -> Result<bool> {
        let args = os_args(["image", "inspect", "--format", "{{.Id}}", tag]);
        let out = self.capture(&args, None, None).await?;
        if out.success() {
            Ok(true)
        } else if out.mentions("no such image") {
            Ok(false)
        } else {
            out.check(&self.describe(&args)).map(|_| false)
        }
    }

    /// `docker build -t <tag> --build-arg K=V… -` with `dockerfile` on stdin (no build context).
    /// Build output lines
    /// are reported to `progress`; the error carries the tail of the output. After a successful
    /// build the image must be in the local image store (a buildx builder without `default-load`
    /// would leave it only in the build cache; that is reported as an error).
    ///
    /// No timeout: wrap the future in one if needed. Dropping it kills the `docker build` client.
    pub async fn build_from_stdin(
        &self,
        tag: &str,
        dockerfile: &str,
        build_inputs: &BTreeMap<String, String>,
        progress: &ProgressSink,
    ) -> Result<()> {
        let args = build_args(tag, build_inputs);
        let mut command = self.command(&args);
        // e.g. line-per-step output from BuildKit.
        command.envs(self.cli.build_environment.iter().map(|(k, v)| (k, v)));
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("could not run {}", self.bin.display()))?;

        let mut stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        let limit = self.cli.limits.build_tail_lines;
        let tail = Mutex::new(VecDeque::with_capacity(limit));

        let write = async {
            let result = stdin.write_all(dockerfile.as_bytes()).await;
            drop(stdin); // EOF: the build starts
            result
        };
        let (written, (), ()) = tokio::join!(
            write,
            forward_lines(stdout, progress, &tail, limit),
            forward_lines(stderr, progress, &tail, limit),
        );
        let status = child.wait().await.context("waiting for docker build")?;
        let tail = tail.into_inner().unwrap_or_else(|e| e.into_inner());
        let tail = Vec::from(tail).join("\n");

        if !status.success() {
            bail!(
                "docker build of {tag} failed (exit {}):\n{tail}",
                status.code().unwrap_or(-1)
            );
        }
        written.context("writing the Dockerfile to docker build")?;
        if !self.image_exists(tag).await? {
            bail!(
                "docker build of {tag} succeeded but the image is not in the local image store \
                 (the active buildx builder may need `--driver-opt default-load=true`)"
            );
        }
        Ok(())
    }

    /// `docker run -d [--network=host -u uid:gid] --name <name> [-u ..] [-w ..] [-e ..]
    /// [--mount ..] [--entrypoint ..] <image> [args]` (no `--rm`); returns the container id. Gives
    /// up after the configured run timeout.
    pub async fn run_detached(&self, spec: &RunSpec) -> Result<String> {
        self.run_detached_within(spec, self.cli.timing.run_timeout)
            .await
    }

    /// [`Docker::run_detached`], giving up with an error after `limit`.
    async fn run_detached_within(&self, spec: &RunSpec, limit: Duration) -> Result<String> {
        if spec.name.is_empty() {
            bail!("docker run needs a container name");
        }
        let args = run_args(spec, RunMode::Detached, self.network);
        let out = self.capture(&args, None, Some(limit)).await?;
        let out = out.check(&format!("docker run -d --name {}", spec.name))?;
        // The id is the last line (a pull may print progress before it).
        let id = out.stdout.lines().last().unwrap_or("").trim();
        if id.is_empty() {
            bail!("docker run -d --name {} printed no container id", spec.name);
        }
        Ok(id.to_string())
    }

    /// `docker run -i --rm [--network=host -u uid:gid] --name <name> [-u ..] [-w ..] [-e ..]
    /// [--mount ..] [--entrypoint ..] <image> [args]` as a command ready for
    /// `AcpConnection::spawn` (stdio and `kill_on_drop` not yet configured).
    pub fn run_interactive_command(&self, spec: &RunSpec) -> Command {
        self.command(&run_args(spec, RunMode::Interactive, self.network))
    }

    /// `docker exec [-i] [-u ..] [-w ..] [-e ..] <container> <args>` as a command (stdio and
    /// `kill_on_drop` not configured). `spec.timeout` is ignored here.
    pub fn exec_command(&self, container: &str, spec: &ExecSpec) -> Command {
        self.command(&exec_args(container, spec))
    }

    /// Run `docker exec` to completion, feeding `stdin` if given (which implies `-i`), and capture
    /// its output. `Ok` whatever the exit code; an error only when `docker` cannot be run, stdin
    /// cannot be written, or `spec.timeout` elapses.
    pub async fn exec_capture(
        &self,
        container: &str,
        spec: &ExecSpec,
        stdin: Option<&[u8]>,
    ) -> Result<ExecOutput> {
        let args = if stdin.is_some() && !spec.interactive {
            let spec = ExecSpec {
                interactive: true,
                ..spec.clone()
            };
            exec_args(container, &spec)
        } else {
            exec_args(container, spec)
        };
        self.capture(&args, stdin, spec.timeout).await
    }

    /// `docker stop -t <timeout_secs> <name>`. Ok if the container does not exist. The client
    /// gives up (an error; the daemon keeps stopping the container) after `timeout_secs` plus
    /// the configured stop margin.
    pub async fn stop(&self, name: &str, timeout_secs: u32) -> Result<()> {
        let args = os_args(["stop", "-t", &timeout_secs.to_string(), name]);
        self.tolerate_missing(&args, self.stop_limit(timeout_secs))
            .await
    }

    /// `docker rm -f <name>`. Ok if the container does not exist. Error after the configured
    /// command timeout.
    pub async fn rm_force(&self, name: &str) -> Result<()> {
        self.tolerate_missing(
            &os_args(["rm", "-f", name]),
            self.cli.timing.command_timeout,
        )
        .await
    }

    /// Names of all containers (running or not) whose name starts with `prefix`, sorted. Error
    /// after the configured command timeout.
    pub async fn ps_names(&self, prefix: &str) -> Result<Vec<String>> {
        self.ps_names_within(prefix, self.cli.timing.command_timeout)
            .await
    }

    /// Client-side bound for `docker stop -t <timeout_secs>`.
    fn stop_limit(&self, timeout_secs: u32) -> Duration {
        Duration::from_secs(timeout_secs.into()) + self.cli.timing.stop_margin
    }

    /// `docker <args>` for error messages, shortened (env values can be long).
    fn describe(&self, args: &[OsString]) -> String {
        describe(args, self.cli.limits.describe_chars)
    }

    /// [`Docker::ps_names`], giving up with an error after `limit`.
    pub async fn ps_names_within(&self, prefix: &str, limit: Duration) -> Result<Vec<String>> {
        let args = os_args(["ps", "-a", "--format", "{{.Names}}"]);
        let out = self.capture(&args, None, Some(limit)).await?;
        let out = out.check(&self.describe(&args))?;
        let mut names: Vec<String> = out
            .stdout
            .lines()
            .map(str::trim)
            .filter(|n| !n.is_empty() && n.starts_with(prefix))
            .map(str::to_string)
            .collect();
        names.sort();
        Ok(names)
    }

    // -----------------------------------------------------------------------------------------

    fn command(&self, args: &[OsString]) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.args(args)
            .envs(self.cli.environment.iter().map(|(k, v)| (k, v)));
        cmd
    }

    /// Run `docker <args>` to completion and capture its output (any exit code).
    async fn capture(
        &self,
        args: &[OsString],
        stdin: Option<&[u8]>,
        timeout: Option<Duration>,
    ) -> Result<ExecOutput> {
        let mut child = self
            .command(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("could not run {}", self.bin.display()))?;

        let pipe = child.stdin.take();
        let write = async move {
            match (pipe, stdin) {
                (Some(mut pipe), Some(bytes)) => {
                    let result = pipe.write_all(bytes).await;
                    drop(pipe); // EOF
                    result
                }
                _ => Ok(()),
            }
        };
        // Write and read concurrently so a large stdin cannot deadlock against full pipes.
        let run = async { tokio::join!(write, child.wait_with_output()) };
        let (written, output) = match timeout {
            None => run.await,
            // On timeout the future (and the child, `kill_on_drop`) is dropped.
            Some(limit) => tokio::time::timeout(limit, run)
                .await
                .map_err(|_| anyhow!("`{}` timed out after {limit:?}", self.describe(args)))?,
        };
        let output = output.with_context(|| format!("waiting for `{}`", self.describe(args)))?;
        let out = ExecOutput {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        if let Err(e) = written
            && out.success()
        {
            // The command exited 0 without reading all of its input.
            return Err(e).with_context(|| format!("writing stdin to `{}`", self.describe(args)));
        }
        Ok(out)
    }

    /// Run a container command where "No such container" counts as success; error after `limit`.
    async fn tolerate_missing(&self, args: &[OsString], limit: Duration) -> Result<()> {
        let out = self.capture(args, None, Some(limit)).await?;
        if out.success() || out.mentions("no such container") {
            Ok(())
        } else {
            out.check(&self.describe(args)).map(|_| ())
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Argument construction (pure, unit-tested)
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunMode {
    /// `-d`
    Detached,
    /// `-i --rm`
    Interactive,
}

fn os_args<'a>(args: impl IntoIterator<Item = &'a str>) -> Vec<OsString> {
    args.into_iter().map(OsString::from).collect()
}

fn build_args(tag: &str, inputs: &BTreeMap<String, String>) -> Vec<OsString> {
    let mut args = os_args(["build", "-t", tag]);
    for (name, value) in inputs {
        args.push("--build-arg".into());
        args.push(format!("{name}={value}").into());
    }
    args.push("-".into());
    args
}

fn run_args(spec: &RunSpec, mode: RunMode, network: DockerNetwork) -> Vec<OsString> {
    let mut args = os_args(["run"]);
    match mode {
        RunMode::Detached => args.push("-d".into()),
        RunMode::Interactive => args.extend(os_args(["-i", "--rm"])),
    }
    // Bridge is Docker's default, so naming it would change the argv macOS runs today. The host
    // network means a Linux engine with no Docker Desktop file-sharing layer, so the image user
    // could not write a data directory owned by this process: run as this process instead.
    // `docker exec` inherits both.
    if network == DockerNetwork::Host {
        args.push("--network=host".into());
        if spec.user.is_none() {
            args.extend(os_args(["-u", &process_user()]));
        }
    }
    args.extend(os_args(["--name", &spec.name]));
    push_common(
        &mut args,
        spec.user.as_deref(),
        spec.workdir.as_deref(),
        &spec.env,
    );
    for mount in &spec.mounts {
        args.push("--mount".into());
        args.push(mount_arg(mount));
    }
    if let Some(entrypoint) = &spec.entrypoint {
        args.extend(os_args(["--entrypoint", entrypoint]));
    }
    args.push(spec.image.as_str().into());
    args.extend(spec.args.iter().map(OsString::from));
    args
}

/// `type=bind,source=<host>,target=<container>`. Unlike `-v`, this allows a colon in the host
/// path. The value is CSV: a field holding a comma, a quote or a line break is quoted, with its
/// quotes doubled.
fn mount_arg(mount: &Mount) -> OsString {
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
    let mut source = b"source=".to_vec();
    source.extend_from_slice(mount.host.as_os_str().as_bytes());
    let target = format!("target={}", mount.container).into_bytes();
    let mut out = b"type=bind".to_vec();
    for field in [source, target] {
        out.push(b',');
        if field
            .iter()
            .any(|b| matches!(b, b',' | b'"' | b'\r' | b'\n'))
        {
            out.push(b'"');
            for &b in &field {
                if b == b'"' {
                    out.push(b'"');
                }
                out.push(b);
            }
            out.push(b'"');
        } else {
            out.extend_from_slice(&field);
        }
    }
    if mount.read_only {
        out.extend_from_slice(b",readonly");
    }
    OsString::from_vec(out)
}

fn exec_args(container: &str, spec: &ExecSpec) -> Vec<OsString> {
    let mut args = os_args(["exec"]);
    if spec.interactive {
        args.push("-i".into());
    }
    push_common(
        &mut args,
        spec.user.as_deref(),
        spec.workdir.as_deref(),
        &spec.env,
    );
    args.push(container.into());
    args.extend(spec.args.iter().map(OsString::from));
    args
}

/// `uid:gid` of this process.
fn process_user() -> String {
    // SAFETY: these only read this process's credentials.
    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };
    format!("{uid}:{gid}")
}

fn push_common(
    args: &mut Vec<OsString>,
    user: Option<&str>,
    workdir: Option<&str>,
    env: &[(String, String)],
) {
    if let Some(user) = user {
        args.extend(os_args(["-u", user]));
    }
    if let Some(workdir) = workdir {
        args.extend(os_args(["-w", workdir]));
    }
    for (key, value) in env {
        args.push("-e".into());
        args.push(format!("{key}={value}").into());
    }
}

/// `docker <args>`, shortened to `max` bytes.
fn describe(args: &[OsString], max: usize) -> String {
    let joined = args
        .iter()
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    let mut text = format!("docker {joined}");
    if text.len() > max {
        let cut = (0..=max)
            .rev()
            .find(|&i| text.is_char_boundary(i))
            .unwrap_or(0);
        text.truncate(cut);
        text.push('…');
    }
    text
}

// ---------------------------------------------------------------------------------------------
// Binary lookup
// ---------------------------------------------------------------------------------------------

fn pick_executable(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|p| is_executable(p)).cloned()
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    // `metadata` follows symlinks (Kiri's `docker` is one).
    std::fs::metadata(path)
        .map(|m| {
            m.is_file() && m.permissions().mode() & crate::contracts::FILES.executable_bits != 0
        })
        .unwrap_or(false)
}

/// Report each non-empty line to `progress` and keep the last `limit` in `tail`.
async fn forward_lines(
    stream: impl AsyncRead + Unpin,
    progress: &ProgressSink,
    tail: &Mutex<VecDeque<String>>,
    limit: usize,
) {
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        progress.report(line);
        let mut tail = tail.lock().unwrap_or_else(|e| e.into_inner());
        if tail.len() >= limit {
            tail.pop_front();
        }
        tail.push_back(line.to_string());
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::config::Settings;
    use crate::config::environment::Environment;
    use crate::timing::TIMING;

    /// The `tests` section of `config/fixtures/host/docker.json`: inputs and timings of these
    /// tests (the rest of that file is the expected packaged settings).
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct TestData {
        /// A fake `docker` body that never answers within the limits below.
        stall_script: String,
        #[serde(deserialize_with = "crate::config::operational::millis")]
        short_limit_ms: Duration,
        /// Upper bound on how long a call given `short_limit_ms` may take.
        #[serde(deserialize_with = "crate::config::operational::millis")]
        elapsed_bound_ms: Duration,
        stop_grace_secs: u32,
        #[serde(deserialize_with = "crate::config::operational::millis")]
        exec_timeout_ms: Duration,
        describe: Describe,
        pipe_input: PipeInput,
        live: Live,
    }

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Describe {
        filler: String,
        length: usize,
        limit: usize,
    }

    /// Larger than a pipe buffer.
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PipeInput {
        line: String,
        repeat: usize,
    }

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Live {
        #[serde(deserialize_with = "crate::config::operational::millis")]
        slow_exec_timeout_ms: Duration,
        stop_grace_secs: u32,
    }

    static TEST_DATA: std::sync::LazyLock<TestData> =
        std::sync::LazyLock::new(|| serde_json::from_value(fixture()["tests"].clone()).unwrap());

    /// `Docker` with the packaged CLI settings for `os`.
    pub(crate) fn docker_at(bin: impl Into<PathBuf>, os: crate::config::Os) -> Docker {
        Docker::with_binary(bin, Settings::defaults_for(os).docker())
    }

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    fn command_argv(cmd: &Command) -> (String, Vec<String>) {
        let std = cmd.as_std();
        (
            std.get_program().to_string_lossy().into_owned(),
            std.get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect(),
        )
    }

    fn full_run_spec() -> RunSpec {
        RunSpec {
            name: "evy-1a2b3c4d-pi".into(),
            image: "evy-runtime-pi:1.8.0-69377cb5".into(),
            mounts: vec![
                Mount::new(
                    "/Users/me/Library/Application Support/EVY/default/runtimes/pi/home",
                    "/home/node/.pi",
                ),
                Mount::new("/data/ws", "/workspace"),
            ],
            env: vec![("A".into(), "1".into()), ("B".into(), "x=y z".into())],
            workdir: Some("/workspace".into()),
            user: Some("1000:1000".into()),
            entrypoint: Some("cat".into()),
            args: vec!["--flag".into(), "value".into()],
        }
    }

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    // ---- argument construction ----

    #[test]
    fn run_detached_argv() {
        assert_eq!(
            strings(&run_args(
                &full_run_spec(),
                RunMode::Detached,
                DockerNetwork::Bridge,
            )),
            v(&[
                "run",
                "-d",
                "--name",
                "evy-1a2b3c4d-pi",
                "-u",
                "1000:1000",
                "-w",
                "/workspace",
                "-e",
                "A=1",
                "-e",
                "B=x=y z",
                "--mount",
                "type=bind,source=/Users/me/Library/Application Support/EVY/default/runtimes/pi/home,target=/home/node/.pi",
                "--mount",
                "type=bind,source=/data/ws,target=/workspace",
                "--entrypoint",
                "cat",
                "evy-runtime-pi:1.8.0-69377cb5",
                "--flag",
                "value",
            ])
        );
    }

    /// `--mount` is CSV (checked against Docker CLI 29.9 with a real bind mount): a colon needs no
    /// quoting, a comma or quote quotes the whole `key=value` field and doubles the quotes.
    #[test]
    fn mount_paths_with_colons_commas_and_quotes() {
        let arg = |host: &str| {
            mount_arg(&Mount::new(host, "/workspace"))
                .into_string()
                .unwrap()
        };
        assert_eq!(
            arg("/tmp/EVY:work"),
            "type=bind,source=/tmp/EVY:work,target=/workspace"
        );
        assert_eq!(
            arg("/tmp/EVY:wo,rk \"q\" x"),
            r#"type=bind,"source=/tmp/EVY:wo,rk ""q"" x",target=/workspace"#
        );
        assert_eq!(
            mount_arg(&Mount::new("/h", "/a,b")).into_string().unwrap(),
            r#"type=bind,source=/h,"target=/a,b""#
        );
    }

    /// A read-only mount ends with Docker's `readonly` flag; the others carry no flag.
    #[test]
    fn read_only_mounts_say_so() {
        assert_eq!(
            mount_arg(&Mount::read_only("/h/p,1", "/opt/p"))
                .into_string()
                .unwrap(),
            r#"type=bind,"source=/h/p,1",target=/opt/p,readonly"#
        );
        assert!(!Mount::new("/h", "/c").read_only);
    }

    #[test]
    fn run_minimal_argv() {
        let spec = RunSpec {
            name: "evy-x-hermes".into(),
            image: "img:1".into(),
            ..RunSpec::default()
        };
        assert_eq!(
            strings(&run_args(&spec, RunMode::Detached, DockerNetwork::Bridge)),
            v(&["run", "-d", "--name", "evy-x-hermes", "img:1"])
        );
    }

    #[test]
    fn run_interactive_command_argv() {
        let docker = docker_at("/opt/bin/docker", crate::config::Os::Macos);
        let spec = RunSpec {
            name: "evy-1a2b3c4d-pi".into(),
            image: "evy-runtime-pi:1.8.0-69377cb5".into(),
            mounts: vec![
                Mount::new("/h/pi-home", "/home/node/.pi"),
                Mount::new("/h/ws", "/workspace"),
            ],
            ..RunSpec::default()
        };
        let (program, args) = command_argv(&docker.run_interactive_command(&spec));
        assert_eq!(program, "/opt/bin/docker");
        assert_eq!(
            args,
            v(&[
                "run",
                "-i",
                "--rm",
                "--name",
                "evy-1a2b3c4d-pi",
                "--mount",
                "type=bind,source=/h/pi-home,target=/home/node/.pi",
                "--mount",
                "type=bind,source=/h/ws,target=/workspace",
                "evy-runtime-pi:1.8.0-69377cb5",
            ])
        );
        // Stdio is left to the caller; everything after the image is the spec's args.
        let (_, args) = command_argv(&docker.run_interactive_command(&full_run_spec()));
        assert_eq!(&args[..3], &v(&["run", "-i", "--rm"])[..]);
        assert_eq!(args.last().unwrap(), "value");
    }

    /// `--network=host` and, unless the spec names a user, this process's `-u` are `docker run`
    /// options in both modes. `docker exec` inherits the container's network and user, so it
    /// repeats neither. Bridge argv is the tests above.
    #[test]
    fn host_network_and_user_are_run_flags_only() {
        let spec = full_run_spec();
        let mut detached = strings(&run_args(&spec, RunMode::Detached, DockerNetwork::Bridge));
        let host = strings(&run_args(&spec, RunMode::Detached, DockerNetwork::Host));
        detached.insert(2, "--network=host".to_string());
        assert_eq!(host, detached);
        let user = process_user();

        let default_user = RunSpec {
            name: "evy-1a2b3c4d-pi".into(),
            image: "evy-runtime-pi:1.8.0-69377cb5".into(),
            ..RunSpec::default()
        };
        assert_eq!(
            strings(&run_args(
                &default_user,
                RunMode::Detached,
                DockerNetwork::Host,
            )),
            v(&[
                "run",
                "-d",
                "--network=host",
                "-u",
                &user,
                "--name",
                "evy-1a2b3c4d-pi",
                "evy-runtime-pi:1.8.0-69377cb5",
            ])
        );
        assert_eq!(
            strings(&run_args(
                &default_user,
                RunMode::Interactive,
                DockerNetwork::Host,
            )),
            v(&[
                "run",
                "-i",
                "--rm",
                "--network=host",
                "-u",
                &user,
                "--name",
                "evy-1a2b3c4d-pi",
                "evy-runtime-pi:1.8.0-69377cb5",
            ])
        );
        let exec = ExecSpec {
            args: v(&["true"]),
            ..ExecSpec::default()
        };
        assert_eq!(
            strings(&exec_args("evy-1a2b3c4d-pi", &exec)),
            v(&["exec", "evy-1a2b3c4d-pi", "true"])
        );
        let (_, args) = command_argv(
            &docker_at("/opt/bin/docker", crate::config::Os::Linux)
                .run_interactive_command(&default_user),
        );
        assert_eq!(
            args,
            v(&[
                "run",
                "-i",
                "--rm",
                "--network=host",
                "-u",
                &user,
                "--name",
                "evy-1a2b3c4d-pi",
                "evy-runtime-pi:1.8.0-69377cb5",
            ])
        );
    }

    #[test]
    fn exec_command_argv() {
        let docker = docker_at("docker", crate::config::Os::Macos);
        // The Hermes ACP process.
        let acp = ExecSpec {
            interactive: true,
            workdir: Some("/workspace".into()),
            args: v(&["hermes", "-p", "evy", "acp"]),
            ..ExecSpec::default()
        };
        let (_, args) = command_argv(&docker.exec_command("evy-1a2b3c4d-hermes", &acp));
        assert_eq!(
            args,
            v(&[
                "exec",
                "-i",
                "-w",
                "/workspace",
                "evy-1a2b3c4d-hermes",
                "hermes",
                "-p",
                "evy",
                "acp",
            ])
        );
        // The Hermes import script, with every option.
        let import = ExecSpec {
            interactive: true,
            workdir: None,
            env: vec![
                ("HERMES_HOME".into(), "/data/profiles/evy".into()),
                ("PYTHONPATH".into(), "/opt/hermes".into()),
            ],
            user: Some("hermes".into()),
            timeout: Some(TEST_DATA.exec_timeout_ms),
            args: v(&["/opt/hermes/.venv/bin/python", "-"]),
        };
        assert_eq!(
            strings(&exec_args("c", &import)),
            v(&[
                "exec",
                "-i",
                "-u",
                "hermes",
                "-e",
                "HERMES_HOME=/data/profiles/evy",
                "-e",
                "PYTHONPATH=/opt/hermes",
                "c",
                "/opt/hermes/.venv/bin/python",
                "-",
            ])
        );
        let plain = ExecSpec {
            args: v(&["hermes", "gateway", "status"]),
            ..ExecSpec::default()
        };
        assert_eq!(
            strings(&exec_args("c", &plain)),
            v(&["exec", "c", "hermes", "gateway", "status"])
        );
    }

    #[test]
    fn build_argv() {
        let inputs = BTreeMap::from([
            ("B_PIN".to_string(), "2".to_string()),
            ("A_PATH".to_string(), "/x y".to_string()),
        ]);
        assert_eq!(
            strings(&build_args("evy-runtime-x:1", &inputs)),
            v(&[
                "build",
                "-t",
                "evy-runtime-x:1",
                "--build-arg",
                "A_PATH=/x y",
                "--build-arg",
                "B_PIN=2",
                "-",
            ])
        );
        // The packaged images pass every input, in name order.
        let pi = crate::runtime::image::pi();
        let args = strings(&build_args(&pi.tag, &pi.build_args));
        assert_eq!(
            args.iter().filter(|a| *a == "--build-arg").count(),
            pi.build_args.len()
        );
    }

    #[test]
    fn describe_truncates() {
        let d = &TEST_DATA.describe;
        let long = d.filler.repeat(d.length);
        let text = describe(&os_args(["exec", "-e", &long]), d.limit);
        assert!(text.starts_with(&format!("docker exec -e {}", d.filler)));
        assert!(text.ends_with('…'));
        assert_eq!(text.chars().count(), d.limit + 1);
        // The packaged limit.
        let max = fixture()["describe_chars"].as_u64().unwrap() as usize;
        assert_eq!(
            Settings::defaults().docker().cli().limits.describe_chars,
            max
        );
        let text =
            docker_at("docker", crate::config::Os::Macos).describe(&os_args(["exec", "-e", &long]));
        assert_eq!(text.chars().count(), max + 1);
    }

    // ---- binary lookup ----

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!("../../../../config/fixtures/host/docker.json")).unwrap()
    }

    fn paths(v: &serde_json::Value) -> Vec<PathBuf> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|p| PathBuf::from(p.as_str().unwrap()))
            .collect()
    }

    fn env_of(v: &serde_json::Value) -> Environment {
        Environment::from_pairs(
            v.as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string())),
        )
    }

    fn docker_settings(env: Environment) -> DockerSettings {
        Settings::resolve(&env).unwrap().docker().clone()
    }

    #[test]
    fn candidate_order() {
        use std::os::unix::ffi::OsStrExt;
        let want = fixture();
        let settings = docker_settings(env_of(&want["binary"]["environment"]));
        assert_eq!(
            settings.binary_candidates(),
            paths(&want["binary"]["candidates"])
        );
        // Unset HOME and PATH are skipped.
        assert_eq!(
            docker_settings(Environment::empty()).binary_candidates(),
            paths(&want["binary"]["default_candidates"])
        );
        // A path that is not Unicode is kept byte for byte.
        let raw = std::ffi::OsStr::from_bytes(b"/opt/d\xffcker/docker");
        let settings = docker_settings(Environment::empty().with("EVY_DOCKER", raw));
        assert_eq!(settings.binary_candidates()[0].as_os_str(), raw);
        // An empty EVY_DOCKER is refused rather than silently ignored.
        assert!(Settings::resolve(&Environment::from_pairs([("EVY_DOCKER", "")])).is_err());
    }

    #[test]
    fn cli_environment_comes_from_the_settings() {
        let want = fixture();
        let cli = Settings::defaults().docker().cli().clone();
        let pairs = |v: &serde_json::Value| -> Vec<(String, String)> {
            v.as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                .collect()
        };
        assert_eq!(cli.environment, pairs(&want["cli_environment"]));
        assert_eq!(cli.build_environment, pairs(&want["build_environment"]));
    }

    #[test]
    fn locate_prefers_env_override_and_skips_missing_or_non_executable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let make = |rel: &str, mode: u32| {
            let p = dir.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
            p
        };
        let home_relative = fixture()["binary"]["home_relative"]
            .as_str()
            .unwrap()
            .to_string();
        let explicit = make("explicit/docker", 0o755);
        make("path1/docker", 0o644); // not executable
        let on_path = make("path2/docker", 0o755);
        let kiri = make(&format!("home/{home_relative}"), 0o755);
        let path = std::env::join_paths([
            dir.path().join("missing"),
            dir.path().join("path1"),
            dir.path().join("path2"),
        ])
        .unwrap();
        let home = dir.path().join("home");

        let pick = |evy: Option<PathBuf>, path: Option<OsString>| {
            let mut env = Environment::empty().with("HOME", home.clone());
            if let Some(evy) = evy {
                env = env.with("EVY_DOCKER", evy);
            }
            if let Some(path) = path {
                env = env.with("PATH", path);
            }
            Docker::locate(&docker_settings(env))
                .ok()
                .map(|d| d.binary().to_path_buf())
        };
        // EVY_DOCKER wins over PATH.
        assert_eq!(
            pick(Some(explicit.clone()), Some(path.clone())),
            Some(explicit)
        );
        // A missing EVY_DOCKER falls through to PATH, skipping a non-executable entry.
        assert_eq!(
            pick(Some(dir.path().join("nope")), Some(path.clone())),
            Some(on_path)
        );
        // Nothing on PATH: the location below HOME.
        assert_eq!(pick(None, None), Some(kiri));
    }

    #[test]
    fn locate_names_every_place_it_looked() {
        let dir = tempfile::tempdir().unwrap();
        let env = Environment::empty()
            .with("EVY_DOCKER", dir.path().join("none"))
            .with("PATH", dir.path().join("bin"));
        let settings = docker_settings(env);
        if pick_executable(settings.binary_candidates()).is_some() {
            return; // a real Docker in a packaged location
        }
        let err = Docker::locate(&settings).unwrap_err().to_string();
        for candidate in settings.binary_candidates() {
            assert!(err.contains(&candidate.display().to_string()), "{err}");
        }
    }

    // ---- behaviour against a fake `docker` script ----

    /// A fake `docker` running `body` under `/bin/sh`. `$D` is a scratch dir; every call's argv is
    /// appended to `$D/argv` (one call per line). Also used by the adapters' tests.
    ///
    /// Always the macOS settings, so a recorded `docker run` line stays the same on either
    /// machine. Tests whose argv depends on the OS build the [`Docker`] with [`docker_at`].
    pub(crate) fn fake_docker(body: &str) -> (tempfile::TempDir, Docker) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("docker");
        let text = format!(
            "#!/bin/sh\nD='{}'\necho \"$*\" >> \"$D/argv\"\n{body}\n",
            dir.path().display()
        );
        std::fs::write(&script, text).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        (dir, docker_at(script, crate::config::Os::Macos))
    }

    pub(crate) fn calls(dir: &tempfile::TempDir) -> Vec<String> {
        std::fs::read_to_string(dir.path().join("argv"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[tokio::test]
    async fn failing_command_error_names_the_command_exit_code_and_stderr() {
        let (_dir, docker) = fake_docker("echo 'Cannot connect to the Docker daemon' >&2\nexit 3");
        let err = docker.version().await.unwrap_err().to_string();
        assert!(
            err.contains("docker version --format {{.Server.Version}}"),
            "{err}"
        );
        assert!(err.contains("exit 3"), "{err}");
        assert!(err.contains("Cannot connect to the Docker daemon"), "{err}");

        let err = docker.ps_names("evy-").await.unwrap_err().to_string();
        assert!(
            err.contains("exit 3") && err.contains("Cannot connect"),
            "{err}"
        );
        let err = docker
            .run_detached(&RunSpec {
                name: "evy-t".into(),
                image: "img".into(),
                ..RunSpec::default()
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("docker run -d --name evy-t failed (exit 3)"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn missing_binary_is_an_error() {
        let docker = docker_at("/definitely/not/here/docker", crate::config::Os::Macos);
        let err = docker.version().await.unwrap_err().to_string();
        assert!(err.contains("/definitely/not/here/docker"), "{err}");
    }

    #[tokio::test]
    async fn version_trims_output() {
        let (_dir, docker) = fake_docker("echo '27.5.1'");
        assert_eq!(docker.version().await.unwrap(), "27.5.1");
    }

    #[tokio::test]
    async fn image_exists_distinguishes_missing_from_errors() {
        let (dir, docker) = fake_docker(
            r#"case "$*" in
  *present*) echo sha256:abc ;;
  *missing*) echo 'Error response from daemon: No such image: missing:1' >&2; exit 1 ;;
  *) echo 'permission denied' >&2; exit 1 ;;
esac"#,
        );
        assert!(docker.image_exists("present:1").await.unwrap());
        assert!(!docker.image_exists("missing:1").await.unwrap());
        let err = docker
            .image_exists("other:1")
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("permission denied"), "{err}");
        assert_eq!(calls(&dir)[0], "image inspect --format {{.Id}} present:1");
    }

    #[tokio::test]
    async fn stop_and_rm_tolerate_missing_containers_only() {
        let (dir, docker) = fake_docker(
            r#"case "$*" in
  *gone*) echo 'Error response from daemon: No such container: gone' >&2; exit 1 ;;
  *busy*) echo 'Error response from daemon: cannot remove container' >&2; exit 1 ;;
  *) echo "$3" ;;
esac"#,
        );
        docker.stop("evy-a", 10).await.unwrap();
        docker.stop("gone", 1).await.unwrap();
        docker.rm_force("evy-a").await.unwrap();
        docker.rm_force("gone").await.unwrap();
        let err = docker.rm_force("busy").await.unwrap_err().to_string();
        assert!(
            err.contains("docker rm -f busy failed (exit 1)")
                && err.contains("cannot remove container"),
            "{err}"
        );
        assert!(docker.stop("busy", 2).await.is_err());
        assert_eq!(
            calls(&dir)[..4],
            v(&[
                "stop -t 10 evy-a",
                "stop -t 1 gone",
                "rm -f evy-a",
                "rm -f gone"
            ])[..]
        );
    }

    /// A daemon that accepted the request and never answers: an error, not a hang.
    #[tokio::test]
    async fn stalled_stop_rm_and_ps_give_up() {
        let (_dir, docker) = fake_docker(&TEST_DATA.stall_script);
        let limit = TEST_DATA.short_limit_ms;
        let started = std::time::Instant::now();
        let err = docker
            .tolerate_missing(&os_args(["rm", "-f", "evy-a"]), limit)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("docker rm -f evy-a` timed out"), "{err}");
        let err = docker
            .ps_names_within("evy-", limit)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("timed out"), "{err}");
        assert!(started.elapsed() < TEST_DATA.elapsed_bound_ms);
        // `docker stop -t <grace>` gets its grace period plus a margin.
        let margin = Duration::from_millis(fixture()["timing_ms"]["stop_margin"].as_u64().unwrap());
        let grace = TEST_DATA.stop_grace_secs;
        assert_eq!(
            docker.stop_limit(grace),
            Duration::from_secs(grace.into()) + margin
        );
    }

    /// The configured command timeout bounds the default `rm` and `ps` calls: a host given a
    /// short limit gives up on a stalled daemon within that limit.
    #[tokio::test]
    async fn configured_command_timeout_bounds_default_calls() {
        let limit = TEST_DATA.short_limit_ms;
        let settings = Settings::defaults_with(|o| {
            o.timing.command_timeout = limit;
            o.timing.poll = limit;
        })
        .unwrap();
        let (dir, _) = fake_docker(&TEST_DATA.stall_script);
        let docker = Docker::with_binary(dir.path().join("docker"), settings.docker());
        let started = std::time::Instant::now();
        let err = docker.rm_force("evy-a").await.unwrap_err().to_string();
        assert!(err.contains("timed out"), "{err}");
        let err = docker.ps_names("evy-").await.unwrap_err().to_string();
        assert!(err.contains("timed out"), "{err}");
        assert!(
            started.elapsed() < TEST_DATA.elapsed_bound_ms,
            "{:?}",
            started.elapsed()
        );
    }

    /// `docker run -d` of an already-built image: a stalled daemon is an error, and the
    /// production bound is long enough that a slow create does not trip it.
    #[tokio::test]
    async fn stalled_run_detached_gives_up() {
        let (_dir, docker) = fake_docker(&TEST_DATA.stall_script);
        let limit = TEST_DATA.short_limit_ms;
        let started = std::time::Instant::now();
        let err = docker
            .run_detached_within(
                &RunSpec {
                    name: "evy-a".into(),
                    image: "img:1".into(),
                    ..RunSpec::default()
                },
                limit,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("docker run -d --name evy-a img:1") && err.contains("timed out after"),
            "{err}"
        );
        assert!(started.elapsed() < TEST_DATA.elapsed_bound_ms);
        let timing = &fixture()["timing_ms"];
        let cli = Settings::defaults().docker().cli().clone();
        for (field, value) in [
            ("command_timeout", cli.timing.command_timeout),
            ("run_timeout", cli.timing.run_timeout),
            ("stop_margin", cli.timing.stop_margin),
        ] {
            assert_eq!(
                value.as_millis() as u64,
                timing[field].as_u64().unwrap(),
                "{field}"
            );
        }
    }

    #[tokio::test]
    async fn ps_names_filters_by_prefix() {
        let (dir, docker) = fake_docker(
            "printf 'redis7\\nevy-1a2b-pi\\nevy-test-9\\n\\nmy-evy-x\\nevy-1a2b-hermes\\n'",
        );
        assert_eq!(
            docker.ps_names("evy-1a2b-").await.unwrap(),
            v(&["evy-1a2b-hermes", "evy-1a2b-pi"])
        );
        assert_eq!(docker.ps_names("evy-").await.unwrap().len(), 3);
        assert_eq!(calls(&dir)[0], "ps -a --format {{.Names}}");
    }

    #[tokio::test]
    async fn run_detached_returns_the_id() {
        let script = "echo 'Unable to find image locally'\necho 'abc123def'";
        let spec = RunSpec {
            name: "evy-x".into(),
            image: "img:1".into(),
            mounts: vec![Mount::new("/h", "/data")],
            ..RunSpec::default()
        };
        let (dir, docker) = fake_docker(script);
        assert_eq!(docker.run_detached(&spec).await.unwrap(), "abc123def");
        assert_eq!(
            calls(&dir),
            v(&["run -d --name evy-x --mount type=bind,source=/h,target=/data img:1"])
        );
        let unnamed = RunSpec {
            image: "img:1".into(),
            ..RunSpec::default()
        };
        assert!(docker.run_detached(&unnamed).await.is_err());
    }

    #[tokio::test]
    async fn exec_capture_feeds_stdin_and_returns_any_exit_code() {
        // Echo stdin back, report argv on stderr, exit 5.
        let (_dir, docker) = fake_docker("cat\necho \"argv: $*\" >&2\nexit 5");
        let spec = ExecSpec {
            env: vec![("IMPORT_FILE".into(), "/data/x.json".into())],
            args: v(&["python", "-"]),
            ..ExecSpec::default()
        };
        // Larger than a pipe buffer, to prove writing and reading run concurrently.
        let input = TEST_DATA
            .pipe_input
            .line
            .repeat(TEST_DATA.pipe_input.repeat);
        let out = docker
            .exec_capture("evy-c", &spec, Some(input.as_bytes()))
            .await
            .unwrap();
        assert_eq!(out.code, 5);
        assert!(!out.success());
        assert_eq!(out.stdout, input);
        // stdin given → `-i` is added.
        assert_eq!(
            out.stderr.trim(),
            "argv: exec -i -e IMPORT_FILE=/data/x.json evy-c python -"
        );
        let err = out.check("import").unwrap_err().to_string();
        assert!(
            err.starts_with("import failed (exit 5): argv: exec -i"),
            "{err}"
        );

        // No stdin: stdin is closed (not inherited) and `-i` is not added.
        let out = docker.exec_capture("evy-c", &spec, None).await.unwrap();
        assert_eq!(out.stdout, "");
        assert_eq!(
            out.stderr.trim(),
            "argv: exec -e IMPORT_FILE=/data/x.json evy-c python -"
        );
    }

    #[tokio::test]
    async fn exec_capture_times_out() {
        let (_dir, docker) = fake_docker(&TEST_DATA.stall_script);
        let limit = TEST_DATA.short_limit_ms;
        let spec = ExecSpec {
            timeout: Some(limit),
            args: v(&["hermes", "gateway", "status"]),
            ..ExecSpec::default()
        };
        let started = std::time::Instant::now();
        let err = docker
            .exec_capture("evy-c", &spec, None)
            .await
            .unwrap_err()
            .to_string();
        assert!(started.elapsed() < TEST_DATA.elapsed_bound_ms);
        assert!(
            err.contains("docker exec evy-c hermes gateway status")
                && err.contains(&format!("timed out after {limit:?}")),
            "{err}"
        );
    }

    #[tokio::test]
    async fn build_streams_progress_and_reports_the_tail_on_failure() {
        // Saves the Dockerfile from stdin, prints 100 lines across stdout and stderr, fails.
        let (dir, docker) = fake_docker(
            r##"if [ "$1" = build ]; then
  cat > "$D/Dockerfile"
  echo "BUILDKIT_PROGRESS=$BUILDKIT_PROGRESS"
  i=1; while [ $i -le 99 ]; do echo "#$i step $i" >&2; i=$((i+1)); done
  echo 'ERROR: failed to solve: process "/bin/sh -c false" did not complete successfully' >&2
  exit 1
fi"##,
        );
        let (sink, mut rx) = ProgressSink::channel();
        let err = docker
            .build_from_stdin("evy-runtime-x:1", "FROM scratch\n", &BTreeMap::new(), &sink)
            .await
            .unwrap_err()
            .to_string();
        drop(sink);
        let mut lines = Vec::new();
        while let Ok(line) = rx.try_recv() {
            lines.push(line);
        }
        assert_eq!(lines.len(), 101, "every line reaches the progress sink");
        for (k, val) in &Settings::defaults().docker().cli().build_environment {
            assert!(lines.contains(&format!("{k}={val}")), "{k}");
        }
        assert!(lines.contains(&"#1 step 1".to_string()));

        assert!(
            err.starts_with("docker build of evy-runtime-x:1 failed (exit 1):\n"),
            "{err}"
        );
        assert!(err.contains("#99 step 99"), "{err}");
        assert!(err.contains("ERROR: failed to solve"), "{err}");
        assert!(!err.contains("#1 step 1\n"), "only the tail: {err}");
        let tail = fixture()["build_tail_lines"].as_u64().unwrap() as usize;
        assert_eq!(err.lines().count(), 1 + tail);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("Dockerfile")).unwrap(),
            "FROM scratch\n"
        );
        assert_eq!(calls(&dir)[0], "build -t evy-runtime-x:1 -");
    }

    #[tokio::test]
    async fn build_checks_the_image_landed() {
        let (_dir, docker) = fake_docker(
            r#"case "$1" in
  build) cat > /dev/null; echo '#1 DONE' ;;
  image) [ -f "$D/loaded" ] || { echo 'Error: No such image: t:1' >&2; exit 1; } ;;
esac"#,
        );
        let err = docker
            .build_from_stdin(
                "t:1",
                "FROM scratch\n",
                &BTreeMap::new(),
                &ProgressSink::discard(),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("not in the local image store"), "{err}");

        std::fs::write(_dir.path().join("loaded"), "").unwrap();
        docker
            .build_from_stdin(
                "t:1",
                "FROM scratch\n",
                &BTreeMap::new(),
                &ProgressSink::discard(),
            )
            .await
            .unwrap();
    }

    // ---- live ----

    /// Removes the tagged images when dropped (after the containers using them).
    struct RemoveImagesOnDrop {
        docker: Docker,
        tags: Vec<String>,
    }

    impl Drop for RemoveImagesOnDrop {
        fn drop(&mut self) {
            for tag in &self.tags {
                let _ = std::process::Command::new(self.docker.binary())
                    .args(["image", "rm", tag])
                    .output();
            }
        }
    }

    /// Removes the named containers when dropped, even if the test panics.
    struct RemoveOnDrop {
        docker: Docker,
        names: Vec<String>,
    }

    impl Drop for RemoveOnDrop {
        fn drop(&mut self) {
            for name in &self.names {
                let _ = std::process::Command::new(self.docker.binary())
                    .args(["rm", "-f", name])
                    .output();
            }
        }
    }

    /// Builds both runtime images from the packaged resources under isolated test tags, checks
    /// their versions and mount paths, and exercises every helper against a throwaway container.
    /// The test tags are removed afterwards; the layers stay in the build cache.
    /// Run with: `cargo test -p evy-host --lib docker -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "needs Docker; builds the Pi and Hermes runtime images"]
    async fn live_build_run_exec_stop() {
        use crate::runtime::image;
        use std::time::Instant;

        let settings = Settings::resolve(&Environment::from_process()).expect("settings");
        let docker = Docker::locate(settings.docker()).expect("docker binary");
        let version = docker.version().await.expect("docker daemon");
        eprintln!("docker {} (server {version})", docker.binary().display());

        let test_tag = format!(
            "test-{}-{}",
            std::process::id(),
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        let pi_tag = format!("{}-{test_tag}", image::pi().tag);
        let hermes_tag = format!("{}-{test_tag}", image::hermes().tag);
        let _images = RemoveImagesOnDrop {
            docker: docker.clone(),
            tags: vec![pi_tag.clone(), hermes_tag.clone()],
        };

        // Build both images through the same path the adapters use.
        for (tag, dockerfile, inputs) in [
            (&pi_tag, &image::pi().dockerfile, &image::pi().build_args),
            (
                &hermes_tag,
                &image::hermes().dockerfile,
                &image::hermes().build_args,
            ),
        ] {
            let (sink, mut rx) = ProgressSink::channel();
            let started = Instant::now();
            docker
                .build_from_stdin(tag, dockerfile, inputs, &sink)
                .await
                .unwrap_or_else(|e| panic!("{e:#}"));
            drop(sink);
            let mut count = 0;
            while rx.try_recv().is_ok() {
                count += 1;
            }
            eprintln!(
                "built {tag} in {:.1?} ({count} progress lines)",
                started.elapsed()
            );
            assert!(count > 0);
            assert!(docker.image_exists(tag).await.unwrap());
        }
        assert!(!docker.image_exists("evy-test-missing:none").await.unwrap());

        // The images declare the paths the adapters mount and report the pinned versions.
        let inspect = |tag: &str, format: &str| {
            let out = std::process::Command::new(docker.binary())
                .args(["image", "inspect", "--format", format, tag])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let volumes = inspect(&pi_tag, "{{json .Config.Volumes}}");
        assert!(volumes.contains(&image::pi().container.home), "{volumes}");
        assert!(
            volumes.contains(&image::pi().container.workspace),
            "{volumes}"
        );
        assert_eq!(
            inspect(&hermes_tag, "{{.Config.WorkingDir}}"),
            image::hermes().container.data
        );
        let pi_label = inspect(&pi_tag, "{{json .Config.Labels}}");
        assert!(pi_label.contains(&image::pi().versions["pi"]), "{pi_label}");
        let hermes_version = std::process::Command::new(docker.binary())
            .args(["run", "--rm", &hermes_tag, "--version"])
            .output()
            .unwrap();
        let hermes_version = String::from_utf8_lossy(&hermes_version.stdout);
        eprintln!("hermes --version: {}", hermes_version.trim());
        assert!(
            hermes_version.contains(&image::hermes().versions["hermes"]),
            "{hermes_version}"
        );

        let unique = format!(
            "{}-{}",
            std::process::id(),
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        let name = format!("evy-test-{unique}");
        let cat_name = format!("evy-test-{unique}-cat");
        let _cleanup = RemoveOnDrop {
            docker: docker.clone(),
            names: vec![name.clone(), cat_name.clone()],
        };

        // A long-lived container: entrypoint override, mount, env, workdir, user.
        let mount_dir = tempfile::tempdir().unwrap();
        std::fs::write(mount_dir.path().join("hello.txt"), "from the host\n").unwrap();
        docker.rm_force(&name).await.unwrap();
        let spec = RunSpec {
            name: name.clone(),
            image: pi_tag.clone(),
            mounts: vec![Mount::new(mount_dir.path(), "/mnt/evy")],
            env: vec![("EVY_GREETING".into(), "hi there".into())],
            workdir: Some("/mnt/evy".into()),
            user: Some("node".into()),
            entrypoint: Some("sleep".into()),
            args: v(&["infinity"]),
        };
        let id = docker.run_detached(&spec).await.unwrap();
        assert!(id.len() >= 12, "{id}");
        assert!(docker.ps_names("evy-test-").await.unwrap().contains(&name));

        // Exec with stdin, env, workdir; the container writes back into the bind mount.
        let exec = ExecSpec {
            env: vec![("EVY_X".into(), "y".into())],
            workdir: Some("/tmp".into()),
            timeout: Some(TEST_DATA.exec_timeout_ms),
            args: v(&[
                "sh",
                "-c",
                "pwd; whoami; echo \"$EVY_GREETING/$EVY_X\"; cat /mnt/evy/hello.txt; \
                 cat; echo written > /mnt/evy/from-container.txt",
            ]),
            ..ExecSpec::default()
        };
        let out = docker
            .exec_capture(&name, &exec, Some(b"piped in\n"))
            .await
            .unwrap()
            .check("exec")
            .unwrap();
        assert_eq!(
            out.stdout,
            "/tmp\nnode\nhi there/y\nfrom the host\npiped in\n"
        );
        assert_eq!(
            std::fs::read_to_string(mount_dir.path().join("from-container.txt")).unwrap(),
            "written\n"
        );

        // Exit codes come back as data.
        let fail = ExecSpec {
            args: v(&["sh", "-c", "echo oops >&2; exit 7"]),
            ..ExecSpec::default()
        };
        let out = docker.exec_capture(&name, &fail, None).await.unwrap();
        assert_eq!((out.code, out.stderr.trim()), (7, "oops"));
        let missing = ExecSpec {
            args: v(&["definitely-not-a-command"]),
            ..ExecSpec::default()
        };
        let out = docker.exec_capture(&name, &missing, None).await.unwrap();
        eprintln!("missing command: exit {} ({})", out.code, out.stderr.trim());
        assert_eq!(out.code, 127);

        // Timeout.
        let slow = ExecSpec {
            args: v(&["sleep", "30"]),
            timeout: Some(TEST_DATA.live.slow_exec_timeout_ms),
            ..ExecSpec::default()
        };
        let err = docker.exec_capture(&name, &slow, None).await.unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");

        // Stop (sleep ignores SIGTERM as PID 1, so this waits out the timeout), then remove.
        let started = Instant::now();
        docker
            .stop(&name, TEST_DATA.live.stop_grace_secs)
            .await
            .unwrap();
        eprintln!(
            "stop -t {} took {:.1?}",
            TEST_DATA.live.stop_grace_secs,
            started.elapsed()
        );
        let out = docker.exec_capture(&name, &fail, None).await.unwrap();
        eprintln!(
            "exec into a stopped container: exit {} ({})",
            out.code,
            out.stderr.trim()
        );
        assert!(!out.success());
        assert!(docker.ps_names("evy-test-").await.unwrap().contains(&name));
        docker.rm_force(&name).await.unwrap();
        assert!(!docker.ps_names("evy-test-").await.unwrap().contains(&name));
        // Both are fine on a container that no longer exists.
        docker.rm_force(&name).await.unwrap();
        docker
            .stop(&name, TEST_DATA.live.stop_grace_secs)
            .await
            .unwrap();
        let out = docker.exec_capture(&name, &fail, None).await.unwrap();
        eprintln!(
            "exec into a missing container: exit {} ({})",
            out.code,
            out.stderr.trim()
        );
        assert!(!out.success());

        // Interactive run: stdio plumbing through `docker run -i --rm` with `cat` as entrypoint.
        let cat = RunSpec {
            name: cat_name.clone(),
            image: hermes_tag.clone(),
            entrypoint: Some("cat".into()),
            ..RunSpec::default()
        };
        let mut child = docker
            .run_interactive_command(&cat)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(b"hello through docker\n").await.unwrap();
        drop(stdin);
        let out = tokio::time::timeout(TIMING.live(), child.wait_with_output())
            .await
            .expect("cat exits after stdin closes")
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "hello through docker\n"
        );
        // `--rm` removes it once the client has returned.
        let deadline = Instant::now() + TIMING.timeout();
        while docker
            .ps_names(&cat_name)
            .await
            .unwrap()
            .contains(&cat_name)
        {
            assert!(Instant::now() < deadline, "{cat_name} was not removed");
            tokio::time::sleep(TIMING.poll()).await;
        }
        assert!(
            docker
                .ps_names(&format!("evy-test-{unique}"))
                .await
                .unwrap()
                .is_empty()
        );
    }
}
