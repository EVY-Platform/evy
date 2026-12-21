//! What a file tool's call names on disk, read by the host off the engine loop.
//!
//! A path is resolved the way the runtime resolves it, then judged after links: Pi drops a
//! leading `@`, turns Unicode spaces into spaces, expands `~` to its own home and reads
//! `file://` addresses; a Pi read of a missing name also tries the macOS screenshot spellings Pi
//! tries (a narrow space before `AM`/`PM`, a curly apostrophe). Hermes trims the path and expands
//! `~` to the owner's home. A relative path resolves against the session's folder. The checked
//! path is the canonical one, with every existing ancestor's links resolved, and it is the path
//! the allow hands back to the runtime.
//!
//! A change reads the target's existence and SHA-256, bounded; a target that is not a regular
//! file, is too large or cannot be read is unresolved. A change inside EVY's data folder but not
//! inside the runtime's own workspace is protected (step 0 showed a write into Pi's extensions
//! folder runs as code in the next session).

use std::fs;
use std::io::{ErrorKind, Read as _};
use std::path::{Component, Path, PathBuf};

use data_encoding::HEXLOWER;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::{TOOL_FACTS, ToolRule};
use crate::engine::policy::EffectKind;
use crate::runtime::RuntimeKind;
use crate::runtime::policy::{hermes_path_default, hermes_refused_arguments};

/// What one launch's file tools resolve paths against.
#[derive(Clone, Debug)]
pub(crate) struct PathContext {
    pub runtime: RuntimeKind,
    /// The session's folder: a relative path resolves against it.
    pub cwd: PathBuf,
    /// The runtime's workspace, canonical.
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
    /// Not a file tool.
    NotFile,
    /// An argument Hermes would act on that no checked path binds (a V4A patch body, another
    /// profile's files).
    Unbound,
    /// The target cannot be established: what the call named, as given.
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

impl Observation {
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the hook protocol's engine reads it in the next commit"
        )
    )]
    pub(crate) fn target(&self) -> Option<&Target> {
        match self {
            Observation::File(target) => Some(target),
            _ => None,
        }
    }
}

/// Reads the file system: call it off the engine loop.
pub(crate) fn observe(tool: &str, arguments: &Value, paths: &PathContext) -> Observation {
    let Some(ToolRule::File { effect, path, .. }) = TOOL_FACTS.rule(paths.runtime, tool) else {
        return Observation::NotFile;
    };
    let hermes = paths.runtime == RuntimeKind::Hermes;
    if hermes
        && (hermes_refused_arguments(tool).iter())
            .any(|name| arguments.get(name).is_some_and(|v| !v.is_null()))
    {
        return Observation::Unbound;
    }
    let raw = match arguments.get(path) {
        Some(Value::String(raw)) => raw.as_str(),
        None | Some(Value::Null) if hermes => match hermes_path_default(tool) {
            Some(default) => default,
            None => return unresolved(""),
        },
        _ => return unresolved(""),
    };
    let Some(lexical) = lexical(raw, paths) else {
        return unresolved(raw);
    };
    let change = *effect != EffectKind::Read;
    let lexical = if !change && paths.runtime == RuntimeKind::Pi {
        match pi_read_spelling(lexical) {
            Some(found) => found,
            None => return unresolved(raw),
        }
    } else {
        lexical
    };
    let Some(path) = canonical(&lexical) else {
        return unresolved(raw);
    };
    let version = if change {
        match version(&path, paths.max_bytes) {
            Some(version) => Some(version),
            None => return unresolved(raw),
        }
    } else {
        None
    };
    let Some(text) = path.to_str().map(str::to_owned) else {
        return unresolved(raw);
    };
    Observation::File(Target {
        outside: !path.starts_with(&paths.workspace),
        protected: change && path.starts_with(&paths.data) && !path.starts_with(&paths.workspace),
        path: text,
        version,
    })
}

/// A target's version, read again just before a change is committed.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the hook protocol's engine reads it in the next commit"
    )
)]
pub(crate) fn reobserve(path: &str, max_bytes: u64) -> Option<Version> {
    version(Path::new(path), max_bytes)
}

/// The SHA-256 of `path` when it is a regular file of at most `max_bytes`.
#[expect(
    dead_code,
    reason = "the hook protocol's engine reads it in the next commit"
)]
pub(crate) fn digest(path: &str, max_bytes: u64) -> Option<String> {
    match version(Path::new(path), max_bytes)? {
        Version::Sha256(sha) => Some(sha),
        Version::Missing => None,
    }
}

fn unresolved(raw: &str) -> Observation {
    Observation::Unresolved {
        shown: raw.to_owned(),
    }
}

const UNICODE_SPACES: &[char] = &[
    '\u{00A0}', '\u{2000}', '\u{2001}', '\u{2002}', '\u{2003}', '\u{2004}', '\u{2005}', '\u{2006}',
    '\u{2007}', '\u{2008}', '\u{2009}', '\u{200A}', '\u{202F}', '\u{205F}', '\u{3000}',
];

/// The absolute path the runtime acts on, before links: `None` when the runtime would not
/// resolve it to one place.
fn lexical(raw: &str, paths: &PathContext) -> Option<PathBuf> {
    let expanded = match paths.runtime {
        RuntimeKind::Pi => {
            let spaced: String = (raw.chars())
                .map(|c| if UNICODE_SPACES.contains(&c) { ' ' } else { c })
                .collect();
            let bare = spaced.strip_prefix('@').unwrap_or(&spaced).to_owned();
            if bare.starts_with("file://") {
                url::Url::parse(&bare).ok()?.to_file_path().ok()?
            } else {
                home_expanded(&bare, paths.home.as_deref(), false)?
            }
        }
        RuntimeKind::Hermes => home_expanded(raw.trim(), paths.home.as_deref(), true)?,
    };
    if expanded.as_os_str().is_empty() {
        return None;
    }
    normalize(&paths.cwd.join(expanded))
}

/// `~` and `~/…` against `home`. Hermes reads `~name` as another account's home, which EVY does
/// not resolve; Pi takes it as a plain name.
fn home_expanded(path: &str, home: Option<&Path>, accounts: bool) -> Option<PathBuf> {
    if path == "~" {
        return home.map(Path::to_path_buf);
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return home.map(|home| home.join(rest));
    }
    if accounts && path.starts_with('~') {
        return None;
    }
    Some(PathBuf::from(path))
}

/// `.` and `..` removed; `None` when it climbs above the root or is not absolute.
pub(super) fn normalize(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::RootDir => out.push("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() || out.as_os_str().is_empty() {
                    return None;
                }
            }
            Component::Normal(name) => out.push(name),
            Component::Prefix(_) => return None,
        }
    }
    out.is_absolute().then_some(out)
}

/// Pi reads the first of these spellings that exists. A name with other non-ASCII characters
/// may also be found under its decomposed form, which EVY cannot compute, so it is ambiguous.
fn pi_read_spelling(path: PathBuf) -> Option<PathBuf> {
    if fs::symlink_metadata(&path).is_ok() {
        return Some(path);
    }
    let text = path.to_str()?;
    let narrow = narrow_meridiem(text);
    let curly = text.replace('\'', "\u{2019}");
    for spelling in [&narrow, &curly] {
        if spelling != text && fs::symlink_metadata(spelling).is_ok() {
            return Some(PathBuf::from(spelling));
        }
    }
    text.is_ascii().then_some(path)
}

/// ` AM.`/` PM.` (any case) with a narrow no-break space before the meridiem.
fn narrow_meridiem(text: &str) -> String {
    let mut parts = text.split(' ');
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let lower = part.to_ascii_lowercase();
        let meridiem = lower.starts_with("am.") || lower.starts_with("pm.");
        out.push(if meridiem { '\u{202F}' } else { ' ' });
        out.push_str(part);
    }
    out
}

/// `path` with its deepest existing ancestor's links resolved and the missing rest appended. A
/// link that leads nowhere is unresolved: a write through it would land where EVY cannot see.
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
                missing.push(current.file_name()?.to_owned());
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
    if !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    let mut bytes = Vec::new();
    (fs::File::open(path).ok()?)
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    let within = u64::try_from(bytes.len()).is_ok_and(|n| n <= max_bytes);
    within.then(|| Version::Sha256(HEXLOWER.encode(&Sha256::digest(&bytes))))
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
                file => {
                    Version::Sha256(HEXLOWER.encode(&Sha256::digest(fx.files[file].as_bytes())))
                }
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
    fn an_oversized_target_is_unresolved_and_a_reobserved_change_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let file = root.join("notes.txt");
        fs::write(&file, "1234").unwrap();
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
        let paths = PathContext {
            max_bytes: 4,
            ..paths
        };
        let Observation::File(target) = observe("write", &write, &paths) else {
            panic!("a small file is read");
        };
        assert_eq!(reobserve(&target.path, 4), target.version);
        fs::write(&file, "4321").unwrap();
        assert_ne!(reobserve(&target.path, 4), target.version);
        fs::remove_file(&file).unwrap();
        assert_eq!(reobserve(&target.path, 4), Some(Version::Missing));
    }

    #[test]
    fn a_narrow_space_goes_before_each_meridiem_only() {
        assert_eq!(
            narrow_meridiem("/w/Shot 1.02.03 pm.png and AM. x"),
            "/w/Shot 1.02.03\u{202F}pm.png and\u{202F}AM. x"
        );
        assert_eq!(narrow_meridiem("/w/a b"), "/w/a b");
    }

    #[test]
    fn normalize_refuses_climbing_above_the_root() {
        assert_eq!(normalize(Path::new("/a/../b")), Some(PathBuf::from("/b")));
        assert_eq!(normalize(Path::new("/..")), None);
        assert_eq!(normalize(Path::new("a")), None);
    }
}
