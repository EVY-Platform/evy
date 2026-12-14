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
//! | mount | only that directory, read-only, at one container path the profile names | the gate refuses to run if it can write there |
//!
//! The policy directory is outside both writable runtime mounts, so nothing a runtime runs can
//! change its gate or another runtime's. A gate change alters the directory name (and so the
//! mount), never the image: an image is rebuilt only for its own inputs.
//!
//! **Credential.** The token is the one issued when the tool server starts. An adapter restart
//! rewrites `gate.json` with that same token. It travels only in that file, in the read-only policy directory of its
//! own runtime; the runtime is told the file's path (`EVY_GATE_CONFIG`), never the token. It is
//! not in the MCP config or the environment (a process's environment is readable through
//! `/proc/<pid>/environ` by every process of the same user, which a file in the read-only mount is
//! not more exposed than). What keeps it from the model is the gate's own confinement: the file
//! tools stay inside the workspace. A shell would not: it runs as the same user beside the file,
//! which is why the shell group is unavailable (below).
//!
//! **Groups.** `native_tools` in `config/host.json` lists the groups each runtime may use, packaged
//! with `files` for both. A group listed under `unavailable` in `config/runtimes/native_tools.json` is refused when
//! the settings load: `shell` needs an executor isolated from the runtime's home, credentials and
//! the gate credential, which the host does not provide yet.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, bail, ensure};
use data_encoding::HEXLOWER;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::api::LogSink;
use crate::config::{DataLayout, ToolSettings};
use crate::contracts::{MCP, PREFLIGHT};
use crate::runtime::docker::{Mount, RunSpec};
use crate::runtime::image;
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
}

/// `config/runtimes/native_tools.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    /// Each group's tools, by runtime.
    groups: BTreeMap<ToolGroup, BTreeMap<RuntimeKind, Vec<String>>>,
    /// Groups that cannot be enabled, and why.
    unavailable: BTreeMap<ToolGroup, String>,
    /// Every built-in tool of each runtime: refused by the gate unless its group is on.
    builtin_tools: BTreeMap<RuntimeKind, Vec<String>>,
    /// Hermes' toolset for each group (`platform_toolsets.acp`).
    hermes_toolsets: BTreeMap<ToolGroup, String>,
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
struct Staging {
    /// Where the policy directory is mounted in the container.
    mount: String,
    /// The launch credential's file name in the policy directory.
    credential: String,
    /// The variable naming the credential file inside the container.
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

/// Refuses duplicate and unavailable groups.
pub fn check_groups(kind: RuntimeKind, groups: &[ToolGroup]) -> Result<()> {
    let mut seen = BTreeSet::new();
    for group in groups {
        ensure!(
            seen.insert(group),
            "native_tools.{kind}: {group:?} is listed twice"
        );
        if let Some(reason) = CATALOG.unavailable.get(group) {
            bail!("native_tools.{kind}: {group:?} cannot be turned on: {reason}");
        }
    }
    Ok(())
}

/// The native tools `groups` enable in `kind`, in catalog order.
pub fn tools(kind: RuntimeKind, groups: &[ToolGroup]) -> Vec<String> {
    let mut out = Vec::new();
    for group in groups {
        for tool in &CATALOG.groups[group][&kind] {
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

/// Hermes' toolsets for `groups`.
pub fn hermes_toolsets(groups: &[ToolGroup]) -> Vec<String> {
    groups
        .iter()
        .map(|group| CATALOG.hermes_toolsets[group].clone())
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

/// The container path of the policy directory.
pub fn container_dir() -> &'static str {
    &CATALOG.staging.mount
}

/// The container path of `kind`'s gate source.
pub fn container_source(kind: RuntimeKind) -> String {
    format!(
        "{}/{}",
        CATALOG.staging.mount, CATALOG.staging.sources[&kind]
    )
}

/// `kind`'s packaged gate source.
fn source(kind: RuntimeKind) -> &'static str {
    match kind {
        RuntimeKind::Pi => PI_GATE,
        RuntimeKind::Hermes => HERMES_GATE,
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    HEXLOWER.encode(&Sha256::digest(bytes))
}

/// The packaged source's digest (hex SHA-256).
fn digest(kind: RuntimeKind) -> String {
    sha256_hex(source(kind).as_bytes())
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
pub fn stage(layout: &DataLayout, kind: RuntimeKind) -> Result<StagedPolicy> {
    let policy = staged(layout, kind);
    let root = layout.policies_dir();
    crate::config::create_private_dir(&root)?;
    if policy.dir.symlink_metadata().is_ok() && policy.verify().is_err() {
        std::fs::remove_dir_all(&policy.dir)
            .with_context(|| format!("removing {}", policy.dir.display()))?;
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
        .and_then(|()| {
            std::fs::rename(&temporary, &policy.dir)
                .with_context(|| format!("staging {}", policy.dir.display()))
        });
        if let Err(error) = written {
            let _ = std::fs::remove_dir_all(&temporary);
            return Err(error);
        }
    }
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
            std::fs::remove_dir_all(&path)
                .with_context(|| format!("removing {}", path.display()))?;
        }
    }
    Ok(policy)
}

impl StagedPolicy {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The directory is a real directory holding only the gate source and the credential, as
    /// regular files, and the source is the packaged one.
    pub fn verify(&self) -> Result<()> {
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
            sha256_hex(&bytes) == digest(self.kind),
            "{} is not the gate EVY packaged",
            path.display()
        );
        Ok(())
    }

    /// Writes this launch's gate file (owner-only) after checking the gate is intact.
    fn write_credential(&self, launch: &GateConfig) -> Result<()> {
        self.verify()?;
        let bytes = serde_json::to_vec(launch).context("encoding the gate file")?;
        write_atomic_private(&self.dir.join(&CATALOG.staging.credential), &bytes)?;
        self.verify()
    }

    /// The directory, mounted read-only where the gate expects it.
    pub fn mount(&self) -> Mount {
        Mount::read_only(&self.dir, &CATALOG.staging.mount)
    }

    /// `EVY_GATE_CONFIG=<container path of gate.json>`.
    pub fn env(&self) -> (String, String) {
        (
            CATALOG.staging.config_variable.clone(),
            format!("{}/{}", CATALOG.staging.mount, CATALOG.staging.credential),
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
    runtime: RuntimeKind,
    url: String,
    authorization: String,
    protocol: Protocol,
    timeouts_ms: BTreeMap<&'static str, u64>,
    /// The workspace as the container sees it: the only directory the file tools reach.
    workspace: String,
    /// The policy directory as the container sees it: the gate refuses to run if it can write it.
    policy_dir: String,
    /// The enabled native tools.
    tools: Vec<String>,
    /// The built-in tools refused without asking.
    blocked: Vec<String>,
    gate: &'static GateNames,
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
    /// Hermes: the program name the launcher runs as.
    #[serde(skip_serializing_if = "Option::is_none")]
    program: Option<String>,
}

impl GateConfig {
    /// What `kind`'s gate is told for one launch. `program` is Hermes' executable.
    fn new(
        kind: RuntimeKind,
        endpoint: &GateEndpoint,
        groups: &[ToolGroup],
        timing: ToolSettings,
        workspace: &str,
        program: Option<&str>,
    ) -> GateConfig {
        let reasons = &PREFLIGHT.reasons;
        let millis = |d: std::time::Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        let hermes = kind == RuntimeKind::Hermes;
        let rules = &CATALOG.hermes;
        GateConfig {
            runtime: kind,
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
            workspace: workspace.to_owned(),
            policy_dir: CATALOG.staging.mount.clone(),
            tools: tools(kind, groups),
            blocked: blocked(kind, groups),
            gate: &CATALOG.gate,
            changes: hermes.then_some(rules.changes.as_slice()),
            path_defaults: hermes.then_some(&rules.path_defaults),
            refused_arguments: hermes.then_some(&rules.refused_arguments),
            mcp_server: hermes.then_some(MCP.server_name.as_str()),
            program: program.filter(|_| hermes).map(str::to_owned),
        }
    }
}

/// A launch's gate: staged, verified, credential written.
#[derive(Clone, Debug)]
pub struct Activation {
    pub policy: StagedPolicy,
    pub groups: Vec<ToolGroup>,
}

impl Activation {
    /// Mounts the gate read-only and names its file.
    pub fn apply_to(&self, spec: &mut RunSpec) {
        spec.mounts.push(self.policy.mount());
        spec.env.push(self.policy.env());
    }
}

/// What `kind`'s gate is told: the workspace its file tools may reach, and Hermes' executable.
fn launch_config(
    kind: RuntimeKind,
    endpoint: &GateEndpoint,
    groups: &[ToolGroup],
    timing: ToolSettings,
) -> GateConfig {
    let (workspace, program) = match kind {
        RuntimeKind::Pi => (image::pi().container.workspace.as_str(), None),
        RuntimeKind::Hermes => {
            let image = image::hermes();
            (
                image.container.workspace.as_str(),
                image.entrypoint.last().map(String::as_str),
            )
        }
    };
    GateConfig::new(kind, endpoint, groups, timing, workspace, program)
}

/// The gate for one launch of `kind`, or `None` when native tools stay off.
/// No group or no endpoint activates nothing. A group that is on, but whose staged gate is
/// missing or not the packaged one, is logged on `log` and the launch continues without it.
pub fn activate(
    layout: &DataLayout,
    kind: RuntimeKind,
    groups: &[ToolGroup],
    endpoint: Option<&GateEndpoint>,
    timing: ToolSettings,
    log: &LogSink,
) -> Option<Activation> {
    let endpoint = endpoint.filter(|_| !groups.is_empty())?;
    let policy = staged(layout, kind);
    match policy.write_credential(&launch_config(kind, endpoint, groups, timing)) {
        Ok(()) => Some(Activation {
            policy,
            groups: groups.to_vec(),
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

    /// The packaged settings enable the file tools; validation refuses duplicates and the shell,
    /// and an empty list turns native tools off.
    #[test]
    fn files_are_on_by_default_and_the_shell_cannot_be_enabled() {
        let settings = Settings::defaults();
        for kind in RuntimeKind::ALL {
            assert_eq!(settings.native_tools(kind), [ToolGroup::Files], "{kind}");
            let off = settings.clone().with_native_tools(kind, &[]).unwrap();
            assert!(off.native_tools(kind).is_empty(), "{kind}");
            assert!(
                settings
                    .clone()
                    .with_native_tools(kind, &[ToolGroup::Files, ToolGroup::Files])
                    .is_err()
            );
            let shell = settings
                .clone()
                .with_native_tools(kind, &[ToolGroup::Shell])
                .unwrap_err();
            assert!(
                format!("{shell:#}").contains(&CATALOG.unavailable[&ToolGroup::Shell]),
                "{shell:#}"
            );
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
    fn the_policy_directory_is_outside_every_runtime_mount() {
        let (_dir, layout) = layout();
        for mount in layout.runtime_mounts() {
            assert!(!layout.policies_dir().starts_with(&mount));
            assert!(!mount.starts_with(layout.policies_dir()));
        }
    }

    #[test]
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

    #[cfg(unix)]
    #[test]
    fn the_gate_and_its_credential_are_owner_only() {
        use crate::config::Os;
        use crate::runtime::docker::Docker;
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        for kind in RuntimeKind::ALL {
            let (_dir, layout) = layout();
            let policy = stage(&layout, kind).unwrap();
            let activation =
                activate_with(&layout, kind, &[ToolGroup::Files], Some(&endpoint())).unwrap();
            let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
            let files = &crate::contracts::FILES;
            assert_eq!(mode(policy.dir()), files.private_dir_mode);
            assert_eq!(mode(&layout.policies_dir()), files.private_dir_mode);
            for entry in std::fs::read_dir(policy.dir()).unwrap() {
                assert_eq!(mode(&entry.unwrap().path()), files.private_mode);
            }
            let mut spec = RunSpec::default();
            activation.apply_to(&mut spec);
            let mount = &spec.mounts[0];
            assert!(mount.read_only);
            assert_eq!(mount.container, container_dir());
            assert_eq!(mount.host, policy.dir());
            assert_eq!(spec.env, vec![policy.env()]);

            // Native Docker on Linux preserves the host IDs. Its runtime user must be
            // able to read the private credential through the read-only mount.
            let credential = policy
                .dir()
                .join(&CATALOG.staging.credential)
                .metadata()
                .unwrap();
            let user = format!("{}:{}", credential.uid(), credential.gid());
            let settings = Settings::defaults_for(Os::Linux);
            let command =
                Docker::with_binary("docker", settings.docker()).run_interactive_command(&spec);
            let args: Vec<_> = command.as_std().get_args().collect();
            assert!(
                args.windows(2)
                    .any(|pair| pair[0] == "-u" && pair[1] == user.as_str())
            );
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
        let source_path = policy.dir().join(&CATALOG.staging.sources[&kind]);

        std::fs::write(&source_path, format!("{}\n#", source(kind))).unwrap();
        assert!(!go(), "modified");
        stage(&layout, kind).unwrap();
        assert!(go());

        std::fs::write(policy.dir().join("extra.py"), "").unwrap();
        assert!(!go(), "extra file");
        stage(&layout, kind).unwrap();

        #[cfg(unix)]
        {
            let elsewhere = layout.policies_dir().join("copy");
            std::fs::write(&elsewhere, source(kind)).unwrap();
            std::fs::remove_file(&source_path).unwrap();
            std::os::unix::fs::symlink(&elsewhere, &source_path).unwrap();
            assert!(!go(), "a link to an intact copy");
            std::fs::remove_file(&elsewhere).unwrap();
            stage(&layout, kind).unwrap();
        }

        std::fs::remove_dir_all(policy.dir()).unwrap();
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
            let config = serde_json::to_value(launch_config(
                kind,
                &endpoint(),
                &[ToolGroup::Files],
                Settings::defaults().tools(),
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
            assert_eq!(config["policy_dir"], container_dir());
            let hermes = kind == RuntimeKind::Hermes;
            assert_eq!(config.get("mcp_server").is_some(), hermes);
            assert_eq!(config.get("program").is_some(), hermes);
            assert_eq!(config.get("changes").is_some(), hermes);
        }
    }

    /// The credential never shows in logs.
    #[test]
    fn the_endpoint_debug_hides_the_credential() {
        let endpoint = endpoint();
        assert!(!format!("{endpoint:?}").contains(&endpoint.authorization));
    }
}
