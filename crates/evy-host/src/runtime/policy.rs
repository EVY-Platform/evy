//! EVY's gates for the runtimes' native tools: which tools each group enables, how a gate is
//! packaged, staged and verified, and what it is told at launch.
//!
//! A gate is trusted code that runs *inside* a runtime (Pi: an extension, `runtimes/pi/
//! evy-approval.ts`; Hermes: the gateway's launcher, `runtimes/hermes/evy_policy.py`) and asks the
//! host's permission route (`tools::permissions`) before every native tool call. The sources are
//! compiled into the host:
//!
//! | step | what happens | on failure |
//! | --- | --- | --- |
//! | stage (`prepare`) | the source is written to `<data>/policies/<runtime>-<digest>/` through a temporary directory and one rename; older copies of that runtime's gate are removed | the launch below finds no gate |
//! | verify (every `start`) | the directory holds only the source and the credential, as regular files, and the source has the packaged digest | native tools stay off; chat and EVY's tools work |
//! | credential (every `start`) | the adapter rewrites owner-only `gate.json` with the endpoint, the existing token and the rules | as above |
//! | seal | the directory is left readable but not writable (`sealed_dir_mode`); the profile names its real path | the gate refuses to run if it can write there |
//!
//! The policy directory is outside both runtime folders, so the runtimes' own files never mix
//! with a gate. A gate change alters the directory name, never the runtime install: an install
//! is rebuilt only for its own inputs.
//!
//! **Credential.** The token is the one issued when the tool server starts. An adapter restart
//! rewrites `gate.json` with that same token. It travels only in that file, in the sealed policy
//! directory of its own runtime; the runtime is told the file's path (`EVY_GATE_CONFIG`), never
//! the token. It is not in the MCP config or the environment (a process's environment is readable
//! through `/proc/<pid>/environ` by every process of the same user, which an owner-only file is
//! not more exposed than). The file tools stay inside the workspace, but a command does not: it
//! runs as the owner, so in Phase 1 it can reach the owner's files, the network, the runtime's
//! profile and credentials, and this file. EVY's check of a command is information, not a
//! boundary; isolating commands is Phase 2.
//!
//! **Groups.** `native_tools` in `config/host.json` lists the groups each runtime may use, packaged
//! with `files` and `shell` for both. `browser` (the owner's own browser, through the browser's
//! own MCP server: [`super::browser`]) is off until the owner turns it on. Its tools are not the
//! runtime's built-in tools: the gate tells them apart by the server's tool prefix, asks the
//! route before each one like any other native tool, and refuses one the group does not list.
//! Without a working gate the browser server is never started: Pi's gate registers it itself,
//! and Hermes' profile names it only when the gate activated.
//!
//! **Commands.** A command runs as the owner, in the workspace: the gate gives it the owner's own
//! `commands.owner_variables` (`HOME`, `PATH`) from the host's environment, and removes the
//! runtime's own launch variables and `EVY_GATE_CONFIG` ([`CommandEnvironment`]). Pi's own `HOME`
//! stays in EVY's data folder. The one variable EVY adds is this launch's command mark
//! (`commands.mark`): with the mark file the command's shell holds open, it lets the runtime's
//! stop end what a command left running ([`process::MarkPlace`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::api::LogSink;
use crate::config::{DataLayout, ToolSettings};
use crate::contracts::{MCP, PREFLIGHT};
use crate::runtime::browser::BrowserServer;
use crate::runtime::install::{self, HostEnvironment};
use crate::runtime::process::{self, CommandMark};
use crate::runtime::{RuntimeKind, write_atomic_private};
use crate::tools::permissions::{Outcome, PermissionEndpoint, Verb};

const PI_GATE: &str = include_str!("../../../../runtimes/pi/evy-approval.ts");
const HERMES_GATE: &str = include_str!("../../../../runtimes/hermes/evy_policy.py");
const NATIVE_TOOLS_JSON: &str = include_str!("../../../../config/runtimes/native_tools.json");

/// A set of native tools switched on together.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolGroup {
    /// Read, write, edit and search files in the workspace.
    Files,
    /// Run commands.
    Shell,
    /// Drive the owner's own browser.
    Browser,
}

/// `config/runtimes/native_tools.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    /// Each group's built-in tools, by runtime. The browser group is [`BrowserRules::tools`].
    groups: BTreeMap<ToolGroup, BTreeMap<RuntimeKind, Vec<String>>>,
    /// How the shell group's commands run.
    commands: CommandRules,
    /// Every built-in tool of each runtime: refused by the gate unless its group is on.
    builtin_tools: BTreeMap<RuntimeKind, Vec<String>>,
    /// Hermes' toolset for each group of built-in tools (`platform_toolsets.acp`).
    hermes_toolsets: BTreeMap<ToolGroup, String>,
    browser: BrowserRules,
    hermes: HermesRules,
    staging: Staging,
    /// The gate's field names and texts, passed through to it.
    gate: GateNames,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HermesRules {
    /// Tools that change a file: the gate sends the file's version with them.
    changes: Vec<String>,
    /// The path a tool uses when the call names none.
    path_defaults: BTreeMap<String, String>,
    /// Arguments that reach past the one path EVY checks: a call that sets one is refused.
    refused_arguments: BTreeMap<String, Vec<String>>,
    /// `approvals.mode` the profile must keep.
    approvals_mode: String,
    /// The profile key of saved "always allow" command exceptions, emptied on every render.
    allowlist_key: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserRules {
    /// The browser group's tools: the browser server's, named the same in every runtime.
    tools: Vec<String>,
    /// The most characters of a browser tool's reply the gate sends with `complete`.
    reply_chars: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandRules {
    /// Variables a command takes from the owner's environment, not the runtime's.
    owner_variables: Vec<String>,
    /// Prefixes of each runtime's own variables, which a command does not see. The owner's
    /// variables of that name never reach the runtime (the toolchain's allow-list).
    runtime_prefixes: BTreeMap<RuntimeKind, Vec<String>>,
    /// How EVY recognises what a command leaves running ([`process::MarkPlace`]).
    mark: MarkRules,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MarkRules {
    /// The one variable EVY adds to a command's environment.
    variable: String,
    /// The mark file's name in the runtime's folder, next to its process record.
    file: String,
    /// The descriptor a command's shell holds the mark file open on.
    descriptor: u8,
    /// See [`process::MarkPlace::macos_file_flavor`].
    macos_file_flavor: i32,
}

/// Where `kind` keeps the mark of what its commands leave running.
pub fn command_marks(layout: &DataLayout, kind: RuntimeKind) -> process::MarkPlace {
    let rules = &CATALOG.commands.mark;
    process::MarkPlace {
        path: layout.runtime_dir(kind).join(&rules.file),
        variable: rules.variable.clone(),
        descriptor: rules.descriptor,
        macos_file_flavor: rules.macos_file_flavor,
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Staging {
    /// The launch credential's file name in the policy directory.
    credential: String,
    /// The variable naming the credential file.
    config_variable: String,
    /// Hex characters of the source digest in the directory name.
    digest_chars: usize,
    /// Prefix of a directory being staged.
    temporary_prefix: String,
    /// The source's file name, by runtime.
    sources: BTreeMap<RuntimeKind, String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GateNames {
    decision_field: String,
    proceed: String,
    claimed_field: String,
    reason_field: String,
    operation_field: String,
    permit_field: String,
    argument_keys: BTreeMap<String, String>,
    messages: BTreeMap<String, String>,
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    let catalog: Catalog = serde_json::from_str(NATIVE_TOOLS_JSON)
        .unwrap_or_else(|e| panic!("config/runtimes/native_tools.json: {e}"));
    catalog
        .validate()
        .unwrap_or_else(|e| panic!("config/runtimes/native_tools.json: {e:#}"));
    catalog
});

impl Catalog {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.groups.contains_key(&ToolGroup::Browser),
            "the browser group's tools belong in browser.tools"
        );
        for (group, runtimes) in &self.groups {
            ensure!(
                self.hermes_toolsets.contains_key(group),
                "{group:?} has no Hermes toolset"
            );
            for kind in RuntimeKind::ALL {
                let tools = runtimes
                    .get(&kind)
                    .with_context(|| format!("{group:?} lists no {kind:?} tools"))?;
                ensure!(!tools.is_empty(), "{group:?} lists no {kind:?} tools");
                for tool in tools {
                    ensure!(
                        self.builtin_tools[&kind].contains(tool),
                        "{tool} is not a {kind:?} built-in tool"
                    );
                }
            }
        }
        ensure!(!self.browser.tools.is_empty(), "no browser tools");
        for tool in &self.browser.tools {
            ensure!(
                is_browser_tool(tool),
                "{tool} is not a browser server's tool"
            );
        }
        ensure!(self.browser.reply_chars > 0, "browser.reply_chars is zero");
        for tools in self.builtin_tools.values() {
            ensure!(
                !tools.iter().any(|tool| is_browser_tool(tool)),
                "a built-in tool has a browser server's prefix"
            );
        }
        for kind in RuntimeKind::ALL {
            ensure!(
                self.staging.sources.contains_key(&kind),
                "no {kind:?} gate source"
            );
        }
        for tool in &self.hermes.changes {
            ensure!(
                self.builtin_tools[&RuntimeKind::Hermes].contains(tool),
                "{tool} is not a Hermes tool"
            );
        }
        // The names a gate compares replies with are the route's own.
        let proceed = serde_json::to_value(crate::tools::permissions::PrepareReply::Proceed {
            operation: String::new(),
            permit: String::new(),
        })?;
        ensure!(
            proceed[&self.gate.decision_field] == self.gate.proceed.as_str()
                && proceed.get(&self.gate.operation_field).is_some()
                && proceed.get(&self.gate.permit_field).is_some(),
            "gate names do not match the permission route's replies"
        );
        Ok(())
    }
}

/// Whether `tool` is named like a browser server's tool.
fn is_browser_tool(tool: &str) -> bool {
    super::browser::tools_prefixes().any(|prefix| tool.starts_with(prefix))
}

/// Refuses duplicate groups.
pub(crate) fn check_groups(kind: RuntimeKind, groups: &[ToolGroup]) -> Result<()> {
    let mut seen = BTreeSet::new();
    for group in groups {
        ensure!(
            seen.insert(group),
            "native_tools.{kind}: {group:?} is listed twice"
        );
    }
    Ok(())
}

/// The native tools `groups` enable in `kind`, in catalog order.
pub fn tools(kind: RuntimeKind, groups: &[ToolGroup]) -> Vec<String> {
    let mut out = Vec::new();
    for group in groups {
        let group_tools = match group {
            ToolGroup::Browser => &CATALOG.browser.tools,
            _ => &CATALOG.groups[group][&kind],
        };
        for tool in group_tools {
            if !out.contains(tool) {
                out.push(tool.clone());
            }
        }
    }
    out
}

/// The built-in tools of `kind` the gate refuses: every one `groups` do not enable.
pub fn blocked(kind: RuntimeKind, groups: &[ToolGroup]) -> Vec<String> {
    let enabled = tools(kind, groups);
    CATALOG.builtin_tools[&kind]
        .iter()
        .filter(|tool| !enabled.contains(tool))
        .cloned()
        .collect()
}

/// Hermes' toolsets for `groups` of built-in tools (the browser server is named on its own).
pub(crate) fn hermes_toolsets(groups: &[ToolGroup]) -> Vec<String> {
    groups
        .iter()
        .filter_map(|group| CATALOG.hermes_toolsets.get(group).cloned())
        .collect()
}

/// Hermes' `approvals.mode` the profile must keep.
pub(crate) fn hermes_approvals_mode() -> &'static str {
    &CATALOG.hermes.approvals_mode
}

/// The Hermes profile key of saved command exceptions.
pub(crate) fn hermes_allowlist_key() -> &'static str {
    &CATALOG.hermes.allowlist_key
}

/// `kind`'s packaged gate source.
fn source(kind: RuntimeKind) -> &'static str {
    match kind {
        RuntimeKind::Pi => PI_GATE,
        RuntimeKind::Hermes => HERMES_GATE,
    }
}

/// The packaged source's digest (hex SHA-256).
fn digest(kind: RuntimeKind) -> String {
    install::sha256_hex(source(kind).as_bytes())
}

/// How a runtime's gate reaches the host's permission route.
#[derive(Clone, PartialEq, Eq)]
pub struct GateEndpoint {
    url: String,
    authorization: String,
}

impl GateEndpoint {
    /// `authorization` is the whole header value (`Bearer <token>`).
    pub fn new(url: impl Into<String>, authorization: impl Into<String>) -> Self {
        GateEndpoint {
            url: url.into(),
            authorization: authorization.into(),
        }
    }
}

impl fmt::Debug for GateEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GateEndpoint")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

impl From<PermissionEndpoint> for GateEndpoint {
    fn from(endpoint: PermissionEndpoint) -> Self {
        GateEndpoint::new(endpoint.url(), endpoint.authorization())
    }
}

/// A runtime's gate directory under `<data>/policies/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedPolicy {
    kind: RuntimeKind,
    dir: PathBuf,
}

/// `kind`'s gate directory for the packaged source (staged or not).
#[expect(clippy::string_slice, reason = "a digest is ASCII hex")]
pub fn staged(layout: &DataLayout, kind: RuntimeKind) -> StagedPolicy {
    let short = &digest(kind)[..CATALOG.staging.digest_chars];
    StagedPolicy {
        kind,
        dir: layout
            .policies_dir()
            .join(format!("{}-{short}", kind.as_str())),
    }
}

/// Writes `kind`'s packaged gate to its directory, unless an intact copy is already there, and
/// removes older copies. The directory appears whole or not at all.
pub(crate) fn stage(layout: &DataLayout, kind: RuntimeKind) -> Result<StagedPolicy> {
    let policy = staged(layout, kind);
    let root = layout.policies_dir();
    crate::config::create_private_dir(&root)?;
    if policy.dir.symlink_metadata().is_ok() && policy.verify().is_err() {
        install::remove_path(&policy.dir)?;
    }
    if policy.dir.symlink_metadata().is_err() {
        let temporary = root.join(format!(
            "{}{}-{}",
            CATALOG.staging.temporary_prefix,
            kind.as_str(),
            uuid::Uuid::new_v4().simple()
        ));
        crate::config::create_private_dir(&temporary)?;
        let written = write_atomic_private(
            &temporary.join(&CATALOG.staging.sources[&kind]),
            source(kind).as_bytes(),
        )
        .and_then(|()| seal(&temporary))
        .and_then(|()| {
            std::fs::rename(&temporary, &policy.dir)
                .with_context(|| format!("staging {}", policy.dir.display()))
        });
        if let Err(error) = written {
            let _ = install::remove_path(&temporary);
            return Err(error);
        }
    }
    seal(&policy.dir)?;
    policy.verify()?;
    // Older gates of this runtime, and staging left by an interrupted run.
    let own = format!("{}-", kind.as_str());
    let leftover = format!("{}{own}", CATALOG.staging.temporary_prefix);
    for entry in std::fs::read_dir(&root).with_context(|| format!("reading {}", root.display()))? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if path != policy.dir && (name.starts_with(&own) || name.starts_with(&leftover)) {
            install::remove_path(&path)?;
        }
    }
    Ok(policy)
}

/// Leaves `dir` readable but not writable, as a gate requires of its directory.
fn seal(dir: &Path) -> Result<()> {
    install::set_mode(dir, crate::contracts::FILES.sealed_dir_mode)
}

/// Lets the owner change `dir` again (to rewrite the credential).
fn unseal(dir: &Path) -> Result<()> {
    install::set_mode(dir, crate::contracts::FILES.private_dir_mode)
}

impl StagedPolicy {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The gate source the runtime loads.
    pub fn source(&self) -> PathBuf {
        self.dir.join(&CATALOG.staging.sources[&self.kind])
    }

    /// This launch's gate file.
    pub(crate) fn credential(&self) -> PathBuf {
        self.dir.join(&CATALOG.staging.credential)
    }

    /// The directory is a real directory holding only the gate source and the credential, as
    /// regular files, and the source is the packaged one.
    #[expect(
        clippy::unnecessary_debug_formatting,
        reason = "the quoted form shows the exact unexpected file name"
    )]
    pub(crate) fn verify(&self) -> Result<()> {
        let staging = &CATALOG.staging;
        let meta = self
            .dir
            .symlink_metadata()
            .with_context(|| format!("EVY's gate is missing at {}", self.dir.display()))?;
        ensure!(meta.is_dir(), "{} is not a directory", self.dir.display());
        let source = &staging.sources[&self.kind];
        for entry in std::fs::read_dir(&self.dir)
            .with_context(|| format!("reading {}", self.dir.display()))?
        {
            let entry = entry?;
            let name = entry.file_name();
            ensure!(
                name == source.as_str() || name == staging.credential.as_str(),
                "{} holds an unexpected {name:?}",
                self.dir.display()
            );
            ensure!(
                entry.path().symlink_metadata()?.is_file(),
                "{} is not a regular file",
                entry.path().display()
            );
        }
        let path = self.dir.join(source);
        let bytes = std::fs::read(&path)
            .with_context(|| format!("EVY's gate is missing at {}", path.display()))?;
        ensure!(
            install::sha256_hex(&bytes) == digest(self.kind),
            "{} is not the gate EVY packaged",
            path.display()
        );
        Ok(())
    }

    /// Writes this launch's gate file (owner-only) after checking the gate is intact.
    fn write_credential(&self, launch: &GateConfig) -> Result<()> {
        self.verify()?;
        let bytes = serde_json::to_vec(launch).context("encoding the gate file")?;
        unseal(&self.dir)?;
        let written = write_atomic_private(&self.credential(), &bytes);
        seal(&self.dir)?;
        written?;
        self.verify()
    }

    /// `EVY_GATE_CONFIG=<path of gate.json>`.
    pub fn env(&self) -> (String, String) {
        (
            CATALOG.staging.config_variable.clone(),
            self.credential().to_string_lossy().into_owned(),
        )
    }
}

/// The protocol names a gate speaks, from the route's own contract and types.
#[derive(Debug, Serialize)]
struct Protocol {
    version: u32,
    version_field: String,
    verb_field: String,
    /// Each verb's and outcome's wire name, keyed by itself.
    verbs: BTreeMap<String, String>,
    outcomes: BTreeMap<String, String>,
    /// Reasons that mean EVY could not decide (as opposed to a refusal).
    unavailable_reasons: Vec<String>,
}

/// `{name: name}` for each value's serde name.
fn wire_names<T: Serialize>(values: impl IntoIterator<Item = T>) -> BTreeMap<String, String> {
    values
        .into_iter()
        .map(|value| {
            let name = serde_json::to_value(value)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .expect("a unit variant serializes to its name");
            (name.clone(), name)
        })
        .collect()
}

/// The JSON file a gate reads at launch (`gate.json`): its endpoint, credential and rules.
#[derive(Debug, Serialize)]
struct GateConfig {
    url: String,
    authorization: String,
    protocol: Protocol,
    timeouts_ms: BTreeMap<&'static str, u64>,
    /// The workspace: the only directory the file tools reach.
    workspace: String,
    /// The policy directory: the gate refuses to run if it can write it.
    policy_dir: String,
    /// The enabled native tools.
    tools: Vec<String>,
    /// How a command runs.
    commands: CommandEnvironment,
    /// The built-in tools refused without asking.
    blocked: Vec<String>,
    gate: &'static GateNames,
    /// Hermes: the tools that run a command (the `shell` group's).
    #[serde(skip_serializing_if = "Option::is_none")]
    command_tools: Option<Vec<String>>,
    /// Hermes: tools that change a file.
    #[serde(skip_serializing_if = "Option::is_none")]
    changes: Option<&'static [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path_defaults: Option<&'static BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    refused_arguments: Option<&'static BTreeMap<String, Vec<String>>>,
    /// Hermes: EVY's MCP server, whose tools pass (the tool server checks them itself).
    #[serde(skip_serializing_if = "Option::is_none")]
    mcp_server: Option<&'static str>,
    /// Hermes: the program the launcher runs as.
    #[serde(skip_serializing_if = "Option::is_none")]
    program: Option<String>,
    /// The browser tools, when their group is on.
    #[serde(skip_serializing_if = "Option::is_none")]
    browser: Option<BrowserGate>,
}

/// What a gate needs for the browser tools.
#[derive(Debug, Serialize)]
struct BrowserGate {
    /// The browser's MCP server: Pi's gate starts it (Hermes' profile names it).
    server: BrowserServer,
    /// The browser tools the group turns on, as the runtime names them.
    tools: Vec<String>,
    /// The tools whose reply lists the open pages: the gate sends that reply with `complete`.
    reply_tools: Vec<String>,
    /// The most characters of a reply it sends.
    reply_chars: usize,
}

impl GateConfig {
    /// What `kind`'s gate is told for one launch. `program` is Hermes' executable.
    fn new(
        kind: RuntimeKind,
        endpoint: &GateEndpoint,
        groups: &[ToolGroup],
        timing: ToolSettings,
        launch: &GateLaunch,
        policy_dir: &Path,
    ) -> GateConfig {
        let reasons = &PREFLIGHT.reasons;
        let millis = |d: std::time::Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        let hermes = kind == RuntimeKind::Hermes;
        let rules = &CATALOG.hermes;
        let builtin: Vec<ToolGroup> = (groups.iter().copied())
            .filter(|g| *g != ToolGroup::Browser)
            .collect();
        let browser = (launch.browser.clone())
            .filter(|_| groups.contains(&ToolGroup::Browser))
            .map(|server| BrowserGate {
                server,
                tools: tools(kind, &[ToolGroup::Browser]),
                reply_tools: crate::engine::facts::reply_tools(),
                reply_chars: CATALOG.browser.reply_chars,
            });
        GateConfig {
            url: endpoint.url.clone(),
            authorization: endpoint.authorization.clone(),
            protocol: Protocol {
                version: PREFLIGHT.version,
                version_field: PREFLIGHT.envelope.version.clone(),
                verb_field: PREFLIGHT.envelope.verb.clone(),
                verbs: wire_names(Verb::ALL),
                outcomes: wire_names(Outcome::ALL),
                unavailable_reasons: vec![
                    reasons.no_active_turn.clone(),
                    reasons.unavailable.clone(),
                    reasons.no_answer.clone(),
                ],
            },
            timeouts_ms: BTreeMap::from([
                ("prepare", millis(timing.prepare_wait)),
                ("call", millis(timing.tool_wait)),
            ]),
            workspace: launch.workspace.to_string_lossy().into_owned(),
            policy_dir: policy_dir.to_string_lossy().into_owned(),
            tools: tools(kind, &builtin),
            commands: launch.commands.clone(),
            blocked: blocked(kind, groups),
            gate: &CATALOG.gate,
            command_tools: hermes.then(|| tools(kind, &[ToolGroup::Shell])),
            changes: hermes.then_some(rules.changes.as_slice()),
            path_defaults: hermes.then_some(&rules.path_defaults),
            refused_arguments: hermes.then_some(&rules.refused_arguments),
            mcp_server: hermes.then_some(MCP.server_name.as_str()),
            program: launch.program.clone().filter(|_| hermes),
            browser,
        }
    }
}

/// A launch's gate: staged, verified, credential written.
#[derive(Clone, Debug)]
pub(crate) struct Activation {
    pub policy: StagedPolicy,
    pub groups: Vec<ToolGroup>,
    /// The browser's MCP server, when the browser group is on.
    pub browser: Option<BrowserServer>,
}

impl Activation {
    /// The variable that tells the runtime where its gate file is.
    pub fn env(&self) -> (String, String) {
        self.policy.env()
    }
}

/// What a launch tells its gate beyond the endpoint and the rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GateLaunch {
    /// The workspace the file tools may reach, and where every command starts.
    pub workspace: PathBuf,
    /// Hermes: the program its launcher runs as.
    pub program: Option<String>,
    /// How a command runs.
    pub commands: CommandEnvironment,
    /// The browser's MCP server for this launch, when the browser group is on and it resolved
    /// ([`super::browser::launch_groups`]). Without it the browser group stays off.
    pub browser: Option<BrowserServer>,
}

/// The environment a command runs with: the owner's, not the runtime's. The gate applies it on
/// top of the runtime's own environment, which is the toolchain's allow-list plus the launch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct CommandEnvironment {
    /// The owner's own value of each of `commands.owner_variables` the host has.
    pub set: BTreeMap<String, String>,
    /// The runtime's own variables, which a command does not see.
    pub unset: Vec<String>,
    /// Prefixes of the runtime's own variables, which a command does not see either.
    pub unset_prefixes: Vec<String>,
    /// This launch's mark, which every command and what it starts carries: the runtime's stop
    /// ends what a command left running by it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mark: Option<CommandMark>,
}

impl CommandEnvironment {
    /// The same environment, with `mark` on every command.
    pub fn marked(mut self, mark: CommandMark) -> CommandEnvironment {
        self.mark = Some(mark);
        self
    }

    /// The owner's `HOME` and `PATH` from `host`, without `launched` (the runtime's own launch
    /// variables) or the variable naming the gate file. Where the host has no value of its own,
    /// the runtime's stays.
    pub fn owner<'a>(
        kind: RuntimeKind,
        host: &HostEnvironment,
        launched: impl IntoIterator<Item = &'a String>,
    ) -> CommandEnvironment {
        let set: BTreeMap<String, String> = CATALOG
            .commands
            .owner_variables
            .iter()
            .filter_map(|name| host.get(name).map(|value| (name.clone(), value)))
            .collect();
        let unset: BTreeSet<String> = launched
            .into_iter()
            .chain([&CATALOG.staging.config_variable])
            .filter(|name| !CATALOG.commands.owner_variables.contains(name))
            .cloned()
            .collect();
        CommandEnvironment {
            set,
            unset: unset.into_iter().collect(),
            unset_prefixes: CATALOG
                .commands
                .runtime_prefixes
                .get(&kind)
                .cloned()
                .unwrap_or_default(),
            mark: None,
        }
    }
}

/// The gate for one launch of `kind`, or `None` when native tools stay off.
/// No group or no endpoint activates nothing. A group that is on, but whose staged gate is
/// missing or not the packaged one, is logged on `log` and the launch continues without it.
pub(crate) fn activate(
    layout: &DataLayout,
    kind: RuntimeKind,
    groups: &[ToolGroup],
    endpoint: Option<&GateEndpoint>,
    timing: ToolSettings,
    launch: &GateLaunch,
    log: &LogSink,
) -> Option<Activation> {
    // The browser group needs its server.
    let groups: Vec<ToolGroup> = (groups.iter().copied())
        .filter(|g| *g != ToolGroup::Browser || launch.browser.is_some())
        .collect();
    let endpoint = endpoint.filter(|_| !groups.is_empty())?;
    let policy = staged(layout, kind);
    let config = GateConfig::new(kind, endpoint, &groups, timing, launch, policy.dir());
    match policy.write_credential(&config) {
        Ok(()) => Some(Activation {
            policy,
            browser: config.browser.map(|b| b.server),
            groups,
        }),
        Err(error) => {
            log.warn(kind.as_str(), format!("native tools stay off: {error:#}"));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::config::Settings;

    fn layout() -> (tempfile::TempDir, DataLayout) {
        let dir = tempfile::tempdir().unwrap();
        let layout = DataLayout::new(dir.path());
        (dir, layout)
    }

    fn endpoint() -> GateEndpoint {
        GateEndpoint::from(PermissionEndpoint::fixture())
    }

    fn gate_launch(layout: &DataLayout, kind: RuntimeKind) -> GateLaunch {
        GateLaunch {
            workspace: match kind {
                RuntimeKind::Pi => layout.pi_workspace(),
                RuntimeKind::Hermes => layout.hermes_workspace(),
            },
            program: (kind == RuntimeKind::Hermes).then(|| kind.as_str().to_owned()),
            commands: CommandEnvironment::default(),
            browser: None,
        }
    }

    fn activate_with(
        layout: &DataLayout,
        kind: RuntimeKind,
        groups: &[ToolGroup],
        endpoint: Option<&GateEndpoint>,
    ) -> Option<Activation> {
        activate(
            layout,
            kind,
            groups,
            endpoint,
            Settings::defaults().tools(),
            &gate_launch(layout, kind),
            &LogSink::discard(),
        )
    }

    #[test]
    fn the_catalog_loads() {
        for kind in RuntimeKind::ALL {
            assert!(!tools(kind, &[ToolGroup::Files]).is_empty());
            assert!(tools(kind, &[]).is_empty());
        }
    }

    /// The packaged settings enable the file tools and the shell; validation refuses duplicates,
    /// and an empty list turns native tools off.
    #[test]
    fn files_and_the_shell_are_on_by_default() {
        let settings = Settings::defaults();
        for kind in RuntimeKind::ALL {
            assert_eq!(
                settings.native_tools(kind),
                [ToolGroup::Files, ToolGroup::Shell],
                "{kind}"
            );
            let off = settings.clone().with_native_tools(kind, &[]).unwrap();
            assert!(off.native_tools(kind).is_empty(), "{kind}");
            assert!(
                settings
                    .clone()
                    .with_native_tools(kind, &[ToolGroup::Shell, ToolGroup::Shell])
                    .is_err()
            );
            let shell = settings
                .clone()
                .with_native_tools(kind, &[ToolGroup::Shell])
                .unwrap();
            assert_eq!(shell.native_tools(kind), [ToolGroup::Shell], "{kind}");
            assert!(
                blocked(kind, &[ToolGroup::Files, ToolGroup::Shell]).len()
                    < blocked(kind, &[ToolGroup::Files]).len()
            );
        }
    }

    /// A command takes the owner's own `HOME` and `PATH`, and none of the runtime's launch
    /// variables or the gate file's.
    #[test]
    fn a_command_runs_with_the_owners_home_and_path() {
        let host = HostEnvironment::from_vars(
            [("HOME", "/owner"), ("PATH", "/owner/bin"), ("LANG", "C")]
                .map(|(k, v)| (k.into(), v.into())),
        );
        let launched = ["HOME".to_owned(), "RUNTIME_DIR".to_owned()];
        let commands = CommandEnvironment::owner(RuntimeKind::Pi, &host, &launched);
        let owner = &CATALOG.commands.owner_variables;
        assert_eq!(
            commands.set.keys().collect::<Vec<_>>(),
            owner.iter().collect::<Vec<_>>()
        );
        assert_eq!(commands.set[&owner[0]], host.get(&owner[0]).unwrap());
        assert!(commands.unset.contains(&launched[1]));
        assert!(commands.unset.contains(&CATALOG.staging.config_variable));
        assert!(
            !commands
                .unset
                .iter()
                .any(|name| commands.set.contains_key(name))
        );
        // A host without them sets nothing; the runtime's own value stays.
        let bare = CommandEnvironment::owner(
            RuntimeKind::Hermes,
            &HostEnvironment::from_vars([]),
            &launched,
        );
        assert!(bare.set.is_empty());
        assert!(!bare.unset.contains(&launched[0]));
        for kind in RuntimeKind::ALL {
            assert!(
                !CommandEnvironment::owner(kind, &host, &launched)
                    .unset_prefixes
                    .is_empty(),
                "{kind}"
            );
        }
    }

    /// The command mark is the one variable EVY adds: neither an owner's variable nor a runtime's
    /// own; its file is next to the runtime's process record, its descriptor one every shell
    /// takes; and the gate file carries it.
    #[test]
    fn every_command_carries_the_launchs_mark() {
        let (_dir, layout) = layout();
        let rules = &CATALOG.commands;
        for kind in RuntimeKind::ALL {
            let place = command_marks(&layout, kind);
            assert_eq!(
                place.path.parent(),
                Some(layout.runtime_dir(kind).as_path())
            );
            assert!(place.descriptor <= 9);
            assert!(!rules.owner_variables.contains(&place.variable));
            assert!(
                !(rules.runtime_prefixes.values().flatten())
                    .any(|prefix| place.variable.starts_with(prefix.as_str()))
            );
            let mark = place.create().unwrap();
            let commands = CommandEnvironment::owner(kind, &HostEnvironment::from_vars([]), &[])
                .marked(mark.clone());
            let config = GateConfig::new(
                kind,
                &endpoint(),
                &[ToolGroup::Shell],
                Settings::defaults().tools(),
                &GateLaunch {
                    commands,
                    ..gate_launch(&layout, kind)
                },
                &layout.runtime_dir(kind),
            );
            let written = serde_json::to_value(&config).unwrap();
            assert_eq!(written["commands"]["mark"]["value"], mark.value.as_str());
            assert_eq!(written["commands"]["mark"]["prefix"], mark.prefix.as_str());
        }
    }

    /// Every built-in tool a group does not enable is refused, and the enabled ones are not.
    #[test]
    fn blocked_tools_are_the_builtins_left_off() {
        for kind in RuntimeKind::ALL {
            let off = blocked(kind, &[]);
            assert_eq!(off, CATALOG.builtin_tools[&kind]);
            let files = tools(kind, &[ToolGroup::Files]);
            let rest = blocked(kind, &[ToolGroup::Files]);
            assert!(files.iter().all(|tool| !rest.contains(tool)));
            assert_eq!(files.len() + rest.len(), off.len());
        }
    }

    #[test]
    fn the_policy_directory_is_outside_every_runtime_folder() {
        let (_dir, layout) = layout();
        for mount in layout.runtime_folders() {
            assert!(!layout.policies_dir().starts_with(&mount));
            assert!(!mount.starts_with(layout.policies_dir()));
        }
    }

    #[test]
    #[expect(clippy::string_slice, reason = "a digest is ASCII hex")]
    fn staging_writes_the_packaged_source_once_and_replaces_older_gates() {
        let (_dir, layout) = layout();
        for kind in RuntimeKind::ALL {
            let older = layout
                .policies_dir()
                .join(format!("{}-0000", kind.as_str()));
            let interrupted = layout.policies_dir().join(format!(
                "{}{}-x",
                CATALOG.staging.temporary_prefix,
                kind.as_str()
            ));
            std::fs::create_dir_all(&older).unwrap();
            std::fs::create_dir_all(&interrupted).unwrap();
            let policy = stage(&layout, kind).unwrap();
            policy.verify().unwrap();
            let staged_source = policy.dir().join(&CATALOG.staging.sources[&kind]);
            assert_eq!(
                std::fs::read_to_string(&staged_source).unwrap(),
                source(kind)
            );
            assert!(!older.exists() && !interrupted.exists());
            assert!(
                policy
                    .dir()
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .ends_with(&digest(kind)[..CATALOG.staging.digest_chars])
            );
            // Staging again keeps the same directory.
            assert_eq!(stage(&layout, kind).unwrap(), policy);
        }
        // Each runtime keeps its own gate.
        let names: BTreeSet<_> = std::fs::read_dir(layout.policies_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), RuntimeKind::ALL.len());
    }

    /// The gate directory is sealed (readable, not writable), its files owner-only, and the
    /// runtime is told the real path of its gate file.
    #[test]
    fn the_gate_is_sealed_and_its_credential_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;

        for kind in RuntimeKind::ALL {
            let (_dir, layout) = layout();
            let policy = stage(&layout, kind).unwrap();
            let activation =
                activate_with(&layout, kind, &[ToolGroup::Files], Some(&endpoint())).unwrap();
            let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
            let files = &crate::contracts::FILES;
            assert_eq!(mode(policy.dir()), files.sealed_dir_mode);
            assert_eq!(mode(&layout.policies_dir()), files.private_dir_mode);
            for entry in std::fs::read_dir(policy.dir()).unwrap() {
                assert_eq!(mode(&entry.unwrap().path()), files.private_mode);
            }
            let (variable, path) = activation.env();
            assert_eq!(variable, CATALOG.staging.config_variable);
            assert_eq!(Path::new(&path), policy.credential());
            assert!(policy.credential().is_file());
            // Staging again and a new credential keep it sealed.
            stage(&layout, kind).unwrap();
            activate_with(&layout, kind, &[ToolGroup::Files], Some(&endpoint())).unwrap();
            assert_eq!(mode(policy.dir()), files.sealed_dir_mode);
        }
    }

    /// A modified, extended, replaced or missing gate is never activated, and staging again
    /// restores it.
    #[test]
    fn a_tampered_or_missing_gate_is_not_activated() {
        let (_dir, layout) = layout();
        let kind = RuntimeKind::Hermes;
        let go = || activate_with(&layout, kind, &[ToolGroup::Files], Some(&endpoint())).is_some();
        assert!(!go(), "nothing staged yet");
        let policy = stage(&layout, kind).unwrap();
        assert!(go());
        let source_path = policy.source();

        std::fs::write(&source_path, format!("{}\n#", source(kind))).unwrap();
        assert!(!go(), "modified");
        stage(&layout, kind).unwrap();
        assert!(go());

        // Anything running as the owner can unseal the directory first.
        unseal(policy.dir()).unwrap();
        std::fs::write(policy.dir().join("extra.py"), "").unwrap();
        assert!(!go(), "extra file");
        stage(&layout, kind).unwrap();

        #[cfg(unix)]
        {
            let elsewhere = layout.policies_dir().join("copy");
            std::fs::write(&elsewhere, source(kind)).unwrap();
            unseal(policy.dir()).unwrap();
            std::fs::remove_file(&source_path).unwrap();
            std::os::unix::fs::symlink(&elsewhere, &source_path).unwrap();
            assert!(!go(), "a link to an intact copy");
            std::fs::remove_file(&elsewhere).unwrap();
            stage(&layout, kind).unwrap();
        }

        install::remove_path(policy.dir()).unwrap();
        assert!(!go(), "missing");
    }

    /// No group or no endpoint: nothing is staged, mounted or written.
    #[test]
    fn nothing_is_activated_without_a_group_and_an_endpoint() {
        let (_dir, layout) = layout();
        let kind = RuntimeKind::Pi;
        assert!(activate_with(&layout, kind, &[], Some(&endpoint())).is_none());
        assert!(activate_with(&layout, kind, &[ToolGroup::Files], None).is_none());
        assert!(!layout.policies_dir().exists());
    }

    /// The gate file holds the route's own protocol names, the endpoint and the rules.
    #[test]
    fn the_gate_file_speaks_the_routes_protocol() {
        for kind in RuntimeKind::ALL {
            let (_dir, layout) = layout();
            let launch = gate_launch(&layout, kind);
            let policy = staged(&layout, kind);
            let config = serde_json::to_value(GateConfig::new(
                kind,
                &endpoint(),
                &[ToolGroup::Files],
                Settings::defaults().tools(),
                &launch,
                policy.dir(),
            ))
            .unwrap();
            let p = &config["protocol"];
            assert_eq!(p["version"], PREFLIGHT.version);
            for verb in &PREFLIGHT.verbs {
                assert_eq!(p["verbs"][verb], Value::from(verb.as_str()));
            }
            for outcome in &PREFLIGHT.outcomes {
                assert_eq!(p["outcomes"][outcome], Value::from(outcome.as_str()));
            }
            assert_eq!(config["authorization"], endpoint().authorization);
            assert_eq!(
                config["tools"],
                serde_json::json!(tools(kind, &[ToolGroup::Files]))
            );
            assert_eq!(config["policy_dir"], policy.dir().to_str().unwrap());
            assert_eq!(config["workspace"], launch.workspace.to_str().unwrap());
            assert_eq!(
                config["commands"],
                serde_json::to_value(&launch.commands).unwrap()
            );
            let hermes = kind == RuntimeKind::Hermes;
            assert_eq!(config.get("mcp_server").is_some(), hermes);
            assert_eq!(config.get("program").is_some(), hermes);
            assert_eq!(config.get("changes").is_some(), hermes);
        }
    }

    /// The browser group is off until the owner turns it on, and enables the browser server's
    /// tools: never a built-in tool, and no Hermes toolset of its own.
    #[test]
    fn the_browser_group_is_off_by_default_and_names_only_the_servers_tools() {
        let settings = Settings::defaults();
        for kind in RuntimeKind::ALL {
            assert!(
                !settings.native_tools(kind).contains(&ToolGroup::Browser),
                "{kind}"
            );
            let on = (settings.clone())
                .with_native_tools(kind, &[ToolGroup::Files, ToolGroup::Browser])
                .unwrap();
            assert_eq!(
                on.native_tools(kind),
                [ToolGroup::Files, ToolGroup::Browser]
            );
            let browser = tools(kind, &[ToolGroup::Browser]);
            assert!(!browser.is_empty());
            assert!(browser.iter().all(|tool| is_browser_tool(tool)), "{kind}");
            assert_eq!(blocked(kind, &[ToolGroup::Browser]), blocked(kind, &[]));
        }
        assert!(hermes_toolsets(&[ToolGroup::Browser]).is_empty());
    }

    /// A catalog whose browser group names a built-in tool, or whose built-in tools take a
    /// browser server's prefix, is refused.
    #[test]
    fn the_catalog_keeps_browser_and_builtin_tools_apart() {
        let mut catalog: Value = serde_json::from_str(NATIVE_TOOLS_JSON).unwrap();
        let load = |catalog: &Value| {
            serde_json::from_value::<Catalog>(catalog.clone())
                .unwrap()
                .validate()
        };
        load(&catalog).unwrap();
        let builtin = catalog["builtin_tools"]["pi"][0].clone();
        let browser = catalog["browser"]["tools"][0].clone();
        let mut renamed = catalog.clone();
        renamed["browser"]["tools"][0] = builtin;
        assert!(load(&renamed).is_err());
        catalog["builtin_tools"]["pi"]
            .as_array_mut()
            .unwrap()
            .push(browser);
        assert!(load(&catalog).is_err());
    }

    /// With the browser group and its server, the gate learns the server, its tools and which
    /// replies it sends back; without the server the group stays off.
    #[test]
    fn the_gate_file_names_the_browser_server_only_with_the_group() {
        for kind in RuntimeKind::ALL {
            let (dir, layout) = layout();
            stage(&layout, kind).unwrap();
            let server = crate::runtime::browser::fixture_server(dir.path());
            let mut launch = gate_launch(&layout, kind);
            launch.browser = Some(server.clone());
            let groups = [ToolGroup::Files, ToolGroup::Browser];
            let config = serde_json::to_value(GateConfig::new(
                kind,
                &endpoint(),
                &groups,
                Settings::defaults().tools(),
                &launch,
                layout.policies_dir().as_path(),
            ))
            .unwrap();
            let browser = &config["browser"];
            assert_eq!(browser["server"]["command"], server.command);
            assert_eq!(browser["server"]["first_step"], server.first_step);
            assert_eq!(
                browser["tools"],
                serde_json::json!(tools(kind, &[ToolGroup::Browser]))
            );
            assert!(!browser["reply_tools"].as_array().unwrap().is_empty());
            assert_eq!(browser["reply_chars"], CATALOG.browser.reply_chars);
            // The built-in list stays the built-in tools.
            assert_eq!(
                config["tools"],
                serde_json::json!(tools(kind, &[ToolGroup::Files]))
            );
            let on = activate(
                &layout,
                kind,
                &groups,
                Some(&endpoint()),
                Settings::defaults().tools(),
                &launch,
                &LogSink::discard(),
            )
            .unwrap();
            assert_eq!(on.groups, groups);
            assert_eq!(on.browser, Some(server));
            // No server (no install, no supported browser): the other groups still activate.
            let off = activate_with(&layout, kind, &groups, Some(&endpoint())).unwrap();
            assert_eq!(off.groups, [ToolGroup::Files]);
            assert!(off.browser.is_none());
            let written: Value =
                serde_json::from_slice(&std::fs::read(off.policy.credential()).unwrap()).unwrap();
            assert!(written.get("browser").is_none());
            assert!(
                activate_with(&layout, kind, &[ToolGroup::Browser], Some(&endpoint())).is_none()
            );
        }
    }

    /// The credential never shows in logs.
    #[test]
    fn the_endpoint_debug_hides_the_credential() {
        let endpoint = endpoint();
        assert!(!format!("{endpoint:?}").contains(&endpoint.authorization));
    }
}
