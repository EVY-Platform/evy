//! What a file tool's call names on disk, read by the host off the engine loop.
//!
//! EVY hands the runtime back the canonical absolute path it checked, so it accepts only the
//! plain forms both runtimes resolve the same way: a relative path (against the session's
//! folder), an absolute one, `~` or `~/…` against the runtime's effective home when it is known,
//! and Pi's leading `@`. Everything else is unresolved: file URLs, `~name`, `~//…`, surrounding
//! whitespace, and any path, given or canonical, with a character the runtime rewrites
//! (`files.rewrites` in the tool facts), or that a Pi read of a missing file would respell.
//! Links are resolved as the OS resolves them, before `..`. The checked path has every existing
//! ancestor's links resolved.
//!
//! A change reads the target's existence and SHA-256, bounded; a target that is not a regular
//! file, has more than one hard link, is too large or cannot be read is unresolved. A change
//! inside EVY's data folder but not inside the runtime's own workspace is protected (a write
//! into Pi's extensions folder runs as code in the next session). Before a change
//! is committed, and before a reported write counts, the checked path is resolved again and must
//! give the same target.

use std::fs;
use std::io::{ErrorKind, Read as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use super::{TOOL_FACTS, ToolRule};
use crate::engine::policy::EffectKind;
use crate::runtime::RuntimeKind;
use crate::runtime::install::sha256_hex_read;

/// What one launch's file tools resolve paths against.
#[derive(Clone, Debug)]
pub(crate) struct PathContext {
    pub runtime: RuntimeKind,
    /// The session's folder, the workspace root as configured: a relative path resolves
    /// against it.
    pub cwd: PathBuf,
    /// The canonical workspace the launch pinned when it started ([`pin_workspace`]).
    pub workspace: PathBuf,
    /// Where `~` expands to, when the runtime has a home.
    pub home: Option<PathBuf>,
    /// EVY's data folder, canonical.
    pub data: PathBuf,
    /// The largest file whose digest the host reads.
    pub max_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Observation {
    /// An argument Hermes would act on that no checked path binds (a V4A patch body, another
    /// profile's files).
    Unbound,
    /// No target is established: what the call named, as given, and nothing for a tool that is
    /// not a file tool.
    Unresolved {
        shown: String,
    },
    File(Target),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    /// Canonical and absolute.
    pub path: String,
    /// What a change finds there; `None` for a read.
    pub version: Option<Version>,
    pub outside: bool,
    /// A change to EVY's own folder.
    pub protected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Version {
    Missing,
    Sha256(String),
}

#[cfg(test)]
impl Observation {
    pub(crate) fn target(&self) -> Option<&Target> {
        match self {
            Observation::File(target) => Some(target),
            _ => None,
        }
    }
}

/// The canonical workspace a launch judges paths by, pinned when it starts. A root that is a
/// link pins only its own name, which no path resolves to.
pub(crate) fn pin_workspace(root: &Path) -> PathBuf {
    let link = fs::symlink_metadata(root).is_ok_and(|meta| meta.file_type().is_symlink());
    (!link)
        .then(|| canonical(root))
        .flatten()
        .unwrap_or_else(|| root.to_path_buf())
}

/// The path a file tool's call names, read from its arguments alone, for [`Look::observe`].
pub(crate) struct Look {
    raw: String,
    change: bool,
}

impl Look {
    /// What a call with `arguments` of the tool under `rule` names: `Err` with what the
    /// arguments already establish when no look at the file system is needed.
    pub(crate) fn of(rule: Option<&ToolRule>, arguments: &Value) -> Result<Look, Observation> {
        let Some(ToolRule::File {
            effect,
            path,
            default_path,
            unbound,
            ..
        }) = rule
        else {
            return Err(unresolved(""));
        };
        if (unbound.iter()).any(|name| arguments.get(name).is_some_and(|v| !v.is_null())) {
            return Err(Observation::Unbound);
        }
        let raw = match (arguments.get(path), default_path) {
            (Some(Value::String(raw)), _) => raw.as_str(),
            (None | Some(Value::Null), Some(default)) => default,
            _ => return Err(unresolved("")),
        };
        Ok(Look {
            raw: raw.to_owned(),
            change: *effect != EffectKind::Read,
        })
    }

    /// Reads the file system: call it off the engine loop.
    pub(crate) fn observe(&self, paths: &PathContext) -> Observation {
        let resolved =
            absolute(&self.raw, paths).and_then(|path| resolve(&path, self.change, paths));
        match resolved {
            Some(target) => Observation::File(target),
            None => unresolved(&self.raw),
        }
    }
}

/// What a call of `tool` with `arguments` names on disk. Reads the file system.
#[cfg(test)]
pub(crate) fn observe(tool: &str, arguments: &Value, paths: &PathContext) -> Observation {
    let rule = TOOL_FACTS.rule(paths.runtime, tool);
    Look::of(rule, arguments).map_or_else(|known| known, |look| look.observe(paths))
}

/// `read` off the engine loop, if it ends within `wait`. Panics when `read` does.
pub(crate) async fn within<T: Send + 'static>(
    wait: std::time::Duration,
    read: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let read = tokio::task::spawn_blocking(read);
    match tokio::time::timeout(wait, read).await.ok()? {
        Ok(found) => Some(found),
        Err(e) => (e.try_into_panic()).map_or(None, |panic| std::panic::resume_unwind(panic)),
    }
}

/// Whether the change `target` was checked for still finds exactly what it found then: the same
/// canonical path, protection and version.
pub(crate) fn reobserve(target: &Target, paths: &PathContext) -> bool {
    resolve(Path::new(&target.path), true, paths).as_ref() == Some(target)
}

/// The SHA-256 of the file a write of `target` reported, when the checked path still resolves
/// to the same place with the same protection and holds a regular file.
pub(crate) fn written_digest(target: &Target, paths: &PathContext) -> Option<String> {
    let found = resolve(Path::new(&target.path), true, paths)?;
    let same = found.path == target.path
        && found.protected == target.protected
        && found.outside == target.outside;
    match found.version? {
        Version::Sha256(sha) if same => Some(sha),
        _ => None,
    }
}

fn unresolved(raw: &str) -> Observation {
    Observation::Unresolved {
        shown: raw.to_owned(),
    }
}

/// The absolute path a plain form names: `None` for any other form.
fn absolute(raw: &str, paths: &PathContext) -> Option<PathBuf> {
    if raw.is_empty() || raw.trim() != raw || rewritten(paths.runtime, raw) {
        return None;
    }
    let dropped = TOOL_FACTS.files.rewrites[&paths.runtime]
        .strip_prefix
        .as_deref();
    let bare = (dropped.and_then(|prefix| raw.strip_prefix(prefix))).unwrap_or(raw);
    if bare.is_empty() || bare.starts_with("file:") {
        return None;
    }
    let path = if bare == "~" {
        paths.home.clone()?
    } else if let Some(rest) = bare.strip_prefix("~/") {
        if rest.starts_with('/') {
            return None;
        }
        paths.home.as_ref()?.join(rest)
    } else if bare.starts_with('~') {
        return None;
    } else {
        paths.cwd.join(bare)
    };
    path.is_absolute().then_some(path)
}

/// Whether the runtime replaces a character of `text` in every path it is given.
fn rewritten(runtime: RuntimeKind, text: &str) -> bool {
    let rewrites = &TOOL_FACTS.files.rewrites[&runtime];
    text.chars().any(|c| rewrites.characters.contains(&c))
}

/// Whether a read of the missing `text` would try another spelling.
fn respelled(runtime: RuntimeKind, text: &str) -> bool {
    let rewrites = &TOOL_FACTS.files.rewrites[&runtime];
    let lower = text.to_lowercase();
    (rewrites.missing_read.iter()).any(|sequence| lower.contains(sequence.as_str()))
        || (rewrites.missing_read_non_ascii && !text.is_ascii())
}

/// The target at the absolute `path`, judged after links: `None` when the runtime would not
/// act on exactly the canonical path.
fn resolve(path: &Path, change: bool, paths: &PathContext) -> Option<Target> {
    // A workspace root that leads elsewhere than where the launch pinned it resolves nothing.
    let workspace = &paths.workspace;
    if canonical(&paths.cwd).as_ref() != Some(workspace) {
        return None;
    }
    let canonical = canonical(path)?;
    let text = canonical.to_str()?;
    if text.trim() != text || rewritten(paths.runtime, text) {
        return None;
    }
    if !change && fs::symlink_metadata(&canonical).is_err() && respelled(paths.runtime, text) {
        return None;
    }
    let version = if change {
        Some(version(&canonical, paths.max_bytes)?)
    } else {
        None
    };
    Some(Target {
        outside: !canonical.starts_with(workspace),
        protected: change
            && canonical.starts_with(&paths.data)
            && !canonical.starts_with(workspace),
        path: text.to_owned(),
        version,
    })
}

/// `path` with its deepest existing ancestor resolved by the OS (links before `..`) and the
/// missing names appended. A missing `..` or `.`, or a link that leads nowhere, is unresolved:
/// a write through it would land where EVY cannot see.
fn canonical(path: &Path) -> Option<PathBuf> {
    let mut missing = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        match fs::canonicalize(&current) {
            Ok(found) => {
                let mut out = found;
                out.extend(missing.iter().rev());
                return Some(out);
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if fs::symlink_metadata(&current).is_ok() {
                    return None;
                }
                let Some(Component::Normal(name)) = current.components().next_back() else {
                    return None;
                };
                missing.push(name.to_owned());
                current = current.parent()?.to_path_buf();
            }
            Err(_) => return None,
        }
    }
}

fn version(path: &Path, max_bytes: u64) -> Option<Version> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return fs::symlink_metadata(path)
                .is_err()
                .then_some(Version::Missing);
        }
        Err(_) => return None,
    };
    // Another name for the same file may be anywhere, EVY's folder included.
    if !meta.is_file() || meta.nlink() > 1 || meta.len() > max_bytes {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let (sha, read) = sha256_hex_read(file.take(max_bytes.saturating_add(1))).ok()?;
    (read <= max_bytes).then_some(Version::Sha256(sha))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde::Deserialize;

    use super::*;

    /// `config/fixtures/host/paths.json`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        #[allow(dead_code, reason = "documentation inside the fixture")]
        about: String,
        data: String,
        workspaces: BTreeMap<RuntimeKind, String>,
        homes: BTreeMap<RuntimeKind, String>,
        files: BTreeMap<String, String>,
        links: BTreeMap<String, String>,
        tools: BTreeMap<RuntimeKind, BTreeMap<String, String>>,
        cases: Vec<Case>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Case {
        name: String,
        runtime: RuntimeKind,
        tool: String,
        arguments: Value,
        expect: Expect,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    #[expect(clippy::struct_excessive_bools, reason = "one flag per fixture field")]
    struct Expect {
        path: Option<String>,
        #[serde(default)]
        outside: bool,
        #[serde(default)]
        protected: bool,
        /// `missing`, or the file whose content's digest a change reads.
        version: Option<String>,
        #[serde(default)]
        unresolved: bool,
        #[serde(default)]
        unbound: bool,
    }

    fn fill(text: &str, root: &Path) -> String {
        text.replace("{root}", &root.to_string_lossy())
    }

    fn filled(value: &Value, root: &Path) -> Value {
        match value {
            Value::String(text) => Value::String(fill(text, root)),
            Value::Object(map) => (map.iter())
                .map(|(k, v)| (k.clone(), filled(v, root)))
                .collect(),
            other => other.clone(),
        }
    }

    /// Whoever waits for the read can log why it failed.
    #[tokio::test]
    #[should_panic(expected = "the read broke")]
    async fn a_read_that_panics_keeps_its_text() {
        let wait = crate::config::Settings::defaults().tools().observe_wait;
        let _: Option<()> = within(wait, || panic!("the read broke")).await;
    }

    #[test]
    fn paths_resolve_as_each_runtime_resolves_them_and_are_judged_after_links() {
        let fx: Fixture = serde_json::from_str(include_str!(
            "../../../../../config/fixtures/host/paths.json"
        ))
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        for (path, content) in &fx.files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        for (link, target) in &fx.links {
            std::os::unix::fs::symlink(fill(target, &root), root.join(link)).unwrap();
        }
        let max_bytes =
            u64::try_from(crate::config::limits::PACKAGED.tools.max_observed_bytes).unwrap();
        assert!(!fx.cases.is_empty());
        for case in &fx.cases {
            let name = &case.name;
            let workspace = root.join(&fx.workspaces[&case.runtime]);
            let paths = PathContext {
                runtime: case.runtime,
                cwd: workspace.clone(),
                workspace,
                home: Some(root.join(&fx.homes[&case.runtime])),
                data: root.join(&fx.data),
                max_bytes,
            };
            let tool = &fx.tools[&case.runtime][&case.tool];
            let observed = observe(tool, &filled(&case.arguments, &root), &paths);
            let expect = &case.expect;
            if expect.unbound {
                assert_eq!(observed, Observation::Unbound, "{name}");
                continue;
            }
            if expect.unresolved {
                assert!(
                    matches!(observed, Observation::Unresolved { .. }),
                    "{name}: {observed:?}"
                );
                continue;
            }
            let target = observed
                .target()
                .unwrap_or_else(|| panic!("{name}: {observed:?}"));
            let path = root.join(
                expect
                    .path
                    .as_deref()
                    .expect("a resolved case names its path"),
            );
            let version = expect.version.as_deref().map(|version| match version {
                "missing" => Version::Missing,
                file => Version::Sha256(crate::runtime::install::sha256_hex(
                    fx.files[file].as_bytes(),
                )),
            });
            let path = path.to_string_lossy();
            let expected = Target {
                path: path.trim_end_matches('/').to_owned(),
                version,
                outside: expect.outside,
                protected: expect.protected,
            };
            assert_eq!(target, &expected, "{name}");
        }
    }

    #[test]
    fn an_oversized_target_is_unresolved() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fs::write(root.join("notes.txt"), "1234").unwrap();
        let paths = PathContext {
            runtime: RuntimeKind::Pi,
            cwd: root.clone(),
            workspace: root.clone(),
            home: None,
            data: root.join("elsewhere"),
            max_bytes: 3,
        };
        let write = serde_json::json!({"path": "notes.txt", "content": "x"});
        assert!(matches!(
            observe("write", &write, &paths),
            Observation::Unresolved { .. }
        ));
    }

    /// Paths are judged by the workspace the launch pinned. A workspace root
    /// replaced by a link into EVY's folder afterwards, or a link already when the launch
    /// starts, resolves nothing, so that folder never passes for the workspace.
    #[test]
    fn the_workspace_is_the_one_the_launch_pinned() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let (workspace, private) = (root.join("ws"), root.join("data/private"));
        for folder in [&workspace, &private] {
            fs::create_dir_all(folder).unwrap();
        }
        fs::write(private.join("a"), "private").unwrap();
        let paths = || PathContext {
            runtime: RuntimeKind::Pi,
            cwd: workspace.clone(),
            workspace: pin_workspace(&workspace),
            home: None,
            data: root.join("data"),
            max_bytes: 1024,
        };
        let write = |path: &Path| serde_json::json!({"path": path, "content": "x"});
        let pinned = paths();
        assert!(matches!(
            observe("write", &write(Path::new("a")), &pinned),
            Observation::File(_)
        ));
        fs::rename(&workspace, root.join("moved")).unwrap();
        std::os::unix::fs::symlink(&private, &workspace).unwrap();
        for launch in [pinned, paths()] {
            for path in [Path::new("a"), &private.join("a")] {
                assert!(
                    matches!(
                        observe("write", &write(path), &launch),
                        Observation::Unresolved { .. }
                    ),
                    "{}",
                    path.display()
                );
            }
        }
    }

    /// Without the runtime's effective home, `~` names nothing EVY can check.
    #[test]
    fn an_unknown_home_leaves_tilde_unresolved() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let paths = PathContext {
            runtime: RuntimeKind::Hermes,
            cwd: root.clone(),
            workspace: root.clone(),
            home: None,
            data: root.join("data"),
            max_bytes: 1024,
        };
        for path in ["~", "~/notes.txt"] {
            assert!(matches!(
                observe("read_file", &serde_json::json!({"path": path}), &paths),
                Observation::Unresolved { .. }
            ));
        }
    }

    /// A change is committed, and a reported write counts, only while the
    /// checked path still finds the same target. Swapping a parent for a link into EVY's folder
    /// with an identical file, or a missing leaf, is a different target.
    #[test]
    fn a_change_counts_only_while_its_checked_path_finds_the_same_target() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let (workspace, private) = (root.join("ws"), root.join("data/private"));
        for folder in [workspace.join("sub"), private.clone()] {
            fs::create_dir_all(folder).unwrap();
        }
        fs::write(workspace.join("sub/a"), "same").unwrap();
        fs::write(private.join("a"), "same").unwrap();
        let paths = PathContext {
            runtime: RuntimeKind::Pi,
            cwd: workspace.clone(),
            workspace: workspace.clone(),
            home: None,
            data: root.join("data"),
            max_bytes: 1024,
        };
        let target = |path: &str| match observe(
            "write",
            &serde_json::json!({"path": path, "content": "x"}),
            &paths,
        ) {
            Observation::File(target) => target,
            other => panic!("{path}: {other:?}"),
        };
        let (existing, missing) = (target("sub/a"), target("sub/b"));
        assert!(reobserve(&existing, &paths) && reobserve(&missing, &paths));
        assert!(written_digest(&existing, &paths).is_some());
        fs::write(workspace.join("sub/a"), "else").unwrap();
        assert!(!reobserve(&existing, &paths));
        fs::write(workspace.join("sub/a"), "same").unwrap();
        assert!(reobserve(&existing, &paths));

        fs::rename(workspace.join("sub"), workspace.join("old")).unwrap();
        std::os::unix::fs::symlink(&private, workspace.join("sub")).unwrap();
        assert!(!reobserve(&existing, &paths));
        assert!(!reobserve(&missing, &paths));
        assert_eq!(written_digest(&existing, &paths), None);
        let swapped = target("sub/a");
        assert!(swapped.protected, "{swapped:?}");

        // Pi writes in place: another name for the file may be anywhere.
        fs::hard_link(private.join("a"), workspace.join("alias")).unwrap();
        let write = serde_json::json!({"path": "alias", "content": "x"});
        assert!(matches!(
            observe("write", &write, &paths),
            Observation::Unresolved { .. }
        ));
    }
}
