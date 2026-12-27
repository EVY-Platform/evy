//! What EVY does to a profile file that exists: it sets the values it must own, adds a required
//! setting that is absent, and leaves the rest as it is.
//!
//! The rule ([`apply`]) works on trees, for JSON and YAML alike, and a [`ProfileSet`] applies it to
//! the files of one agent. Neither knows Pi or Hermes: what EVY owns in each of their files is data
//! (`config/runtimes/profile-rules.json`).

mod env_lines;

use std::fmt;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use evy_contracts::FILES;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::disk::{write_atomic, write_atomic_private};

/// Puts the files of a changed profile back as they were.
pub type PutBack = Box<dyn FnOnce() -> Result<()> + Send>;

/// The last part of a path that stands for every name EVY owns there.
const ANY_NAME: &str = "*";

/// What EVY owns in one file.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileRules {
    pub(crate) format: Format,
    /// Only the owner may read it.
    pub(crate) private: bool,
    /// Set from EVY's copy at every launch.
    pub(crate) managed: Vec<Managed>,
    /// Added from EVY's copy when absent.
    pub(crate) required: Vec<KeyPath>,
    /// The model the agent runs: set from EVY's copy when I change the model in EVY, and mine at
    /// every launch.
    #[serde(default)]
    pub(crate) model: Vec<Managed>,
}

impl FileRules {
    /// The rules of the write that follows a change of the model in EVY.
    pub(crate) fn of_a_model_change(&self) -> FileRules {
        FileRules {
            managed: self.model.clone(),
            ..self.clone()
        }
    }

    /// The rules of a write that is about these entries of EVY's and nothing else.
    pub(crate) fn of_entries(&self, names: &[String]) -> FileRules {
        let among = |owned: &[String]| {
            let kept: Vec<String> =
                (owned.iter().filter(|name| names.contains(name)).cloned()).collect();
            (!kept.is_empty()).then_some(kept)
        };
        let managed = (self.managed.iter()).filter_map(|managed| {
            let owns = match &managed.owns {
                Owns::Entries(owned) => Owns::Entries(among(owned)?),
                Owns::Names(owned) => Owns::Names(among(owned)?),
                Owns::Whole | Owns::Fields { .. } => return None,
            };
            Some(Managed {
                owns,
                ..managed.clone()
            })
        });
        FileRules {
            managed: managed.collect(),
            required: Vec::new(),
            ..self.clone()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Format {
    Json,
    Yaml,
    /// One value: the whole text.
    Text,
    /// Lines of `NAME=value`: a text of which EVY sets the lines whose names it owns.
    Env,
}

/// The names of the keys that lead to a value, written `a.b.c`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct KeyPath(Vec<String>);

impl TryFrom<String> for KeyPath {
    type Error = anyhow::Error;

    fn try_from(path: String) -> Result<KeyPath> {
        let keys: Vec<String> = path.split('.').map(str::to_owned).collect();
        ensure!(
            keys.iter().all(|key| !key.is_empty() && key != ANY_NAME),
            "{path:?} is not a path of keys"
        );
        Ok(KeyPath(keys))
    }
}

/// A value EVY sets at every launch. One that EVY's copy does not have is taken out of the file.
#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "ManagedRule")]
pub(crate) struct Managed {
    pub(crate) path: KeyPath,
    pub(crate) launches: Launches,
    pub(crate) owns: Owns,
}

/// Which launches EVY's copy has the value in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Launches {
    All,
    Some,
}

/// How much of the value at its path is EVY's. The entries are every one EVY can own, so that it
/// can take out one this launch does not have with no record of what it wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Owns {
    Whole,
    /// Those of a list. One that starts with `*` stands for every text that ends like it.
    Entries(Vec<String>),
    /// The keys of a mapping.
    Names(Vec<String>),
    /// These `fields` of the mappings of a list that have the same value `by` this key as one of
    /// EVY's. One of EVY's that the list does not have is added whole.
    Fields {
        by: String,
        fields: Vec<String>,
    },
}

/// [`Managed`] as it is written: a path that ends in `.*` names the keys of a mapping.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedRule {
    path: String,
    launches: Launches,
    entries: Option<Vec<String>>,
    /// The key that tells the mappings of a list apart: `entries` are then fields of theirs.
    by: Option<String>,
}

impl TryFrom<ManagedRule> for Managed {
    type Error = anyhow::Error;

    fn try_from(rule: ManagedRule) -> Result<Managed> {
        let mapping = (rule.path.strip_suffix(ANY_NAME)).and_then(|path| path.strip_suffix('.'));
        let (path, owns) = match (mapping, rule.entries, rule.by) {
            (Some(path), Some(names), None) => (path.to_owned(), Owns::Names(names)),
            (None, Some(entries), None) => (rule.path, Owns::Entries(entries)),
            (None, Some(fields), Some(by)) => (rule.path, Owns::Fields { by, fields }),
            // Without the names, the path is refused for its last part.
            (_, None, None) => (rule.path, Owns::Whole),
            (_, _, Some(by)) => bail!("{:?}: {by:?} needs a list and its fields", rule.path),
        };
        Ok(Managed {
            path: path.try_into()?,
            launches: rule.launches,
            owns,
        })
    }
}

/// The file `mine` as it must be for this launch, or EVY's copy when there is no file.
pub(crate) fn apply(mine: Option<&Value>, evys: &Value, rules: &FileRules) -> Value {
    let Some(mine) = mine else {
        return evys.clone();
    };
    if let (Format::Env, Some(mine), Some(evys)) = (rules.format, mine.as_str(), evys.as_str()) {
        let owned: Vec<String> = (rules.managed.iter())
            .map(|managed| managed.path.to_string())
            .collect();
        return env_lines::apply(mine, evys, &owned).into();
    }
    let mut tree = mine.clone();
    // First, so that a managed value goes into the whole of a required parent. And again, for the
    // required settings of a parent that was no mapping until a managed value replaced it.
    add_absent(&mut tree, evys, &rules.required);
    for managed in &rules.managed {
        managed.set(&mut tree, evys);
    }
    add_absent(&mut tree, evys, &rules.required);
    tree
}

fn add_absent(tree: &mut Value, evys: &Value, required: &[KeyPath]) {
    for path in required {
        if path.is_absent(tree)
            && let Some(value) = path.get(evys)
        {
            path.put(tree, value.clone());
        }
    }
}

impl Managed {
    fn set(&self, tree: &mut Value, evys: &Value) {
        let evys = self.path.get(evys);
        match (&self.owns, evys) {
            (Owns::Whole, Some(value)) => self.path.put(tree, value.clone()),
            (Owns::Whole, None) => self.path.remove(tree),
            (Owns::Entries(owned), _) => {
                let evys = evys.and_then(Value::as_array);
                let mine = self.path.get(tree).and_then(Value::as_array);
                if evys.is_some() || mine.is_some() {
                    let list = entries(mine, evys, owned);
                    self.path.put(tree, Value::Array(list));
                }
            }
            (Owns::Fields { by, fields }, _) => {
                let evys = evys.and_then(Value::as_array);
                let mine = self.path.get(tree).and_then(Value::as_array);
                let list = with_fields(mine, evys, by, fields);
                self.path.put(tree, Value::Array(list));
            }
            (Owns::Names(owned), _) => {
                let none = Map::new();
                let evys = evys.and_then(Value::as_object).unwrap_or(&none);
                for name in owned.iter().filter(|name| !evys.contains_key(*name)) {
                    self.path.child(name).remove(tree);
                }
                for (name, value) in evys {
                    self.path.child(name).put(tree, value.clone());
                }
            }
        }
    }
}

/// `mine` with all of `evys`, and without those of `owned` that are not among them.
fn entries(mine: Option<&Vec<Value>>, evys: Option<&Vec<Value>>, owned: &[String]) -> Vec<Value> {
    let evys = evys.map_or(&[][..], Vec::as_slice);
    let is_evys = |entry: &Value| {
        let text = entry.as_str();
        text.is_some_and(|text| owned.iter().any(|name| names(name, text)))
    };
    let kept = (mine.into_iter().flatten()).filter(|entry| evys.contains(entry) || !is_evys(entry));
    let mut list: Vec<Value> = kept.cloned().collect();
    for entry in evys {
        if !list.contains(entry) {
            list.push(entry.clone());
        }
    }
    list
}

/// `mine` with the `fields` of each of `evys`, in the mapping that is the same `by` that key.
fn with_fields(
    mine: Option<&Vec<Value>>,
    evys: Option<&Vec<Value>>,
    by: &str,
    fields: &[String],
) -> Vec<Value> {
    let mut list = mine.cloned().unwrap_or_default();
    for entry in evys.into_iter().flatten() {
        let same = |mine: &&mut Value| mine.is_object() && mine.get(by) == entry.get(by);
        let Some(mine) = list.iter_mut().find(same) else {
            list.push(entry.clone());
            continue;
        };
        for field in fields {
            mine[field] = entry[field].clone();
        }
    }
    list
}

fn names(owned: &str, text: &str) -> bool {
    match owned.strip_prefix(ANY_NAME) {
        Some(end) => text.ends_with(end),
        None => text == owned,
    }
}

impl KeyPath {
    fn child(&self, name: &str) -> KeyPath {
        let mut keys = self.0.clone();
        keys.push(name.to_owned());
        KeyPath(keys)
    }

    pub(crate) fn get<'a>(&self, tree: &'a Value) -> Option<&'a Value> {
        (self.0.iter()).try_fold(tree, |at, key| at.as_object()?.get(key))
    }

    /// Whether a key of the path is missing. A value on the way that is no mapping is present.
    fn is_absent(&self, tree: &Value) -> bool {
        let mut at = tree;
        for key in &self.0 {
            let Some(keys) = at.as_object() else {
                return false;
            };
            let Some(value) = keys.get(key) else {
                return true;
            };
            at = value;
        }
        false
    }

    /// The first value on the way to that of the path that is there and is no mapping.
    fn blocked_at(&self, tree: &Value) -> Option<KeyPath> {
        let (_, parents) = self.0.split_last()?;
        let mut at = tree;
        for (depth, key) in parents.iter().enumerate() {
            at = at.get(key)?;
            if !at.is_object() {
                return Some(KeyPath(parents[..=depth].to_vec()));
            }
        }
        None
    }

    /// Sets the value. What is on the way and is no mapping becomes one.
    fn put(&self, tree: &mut Value, value: Value) {
        let mut at = tree;
        for key in &self.0 {
            if !at.is_object() {
                *at = Value::Object(Map::new());
            }
            at = &mut at[key];
        }
        *at = value;
    }

    /// Takes the key out. The others keep their order.
    fn remove(&self, tree: &mut Value) {
        let Some((last, parents)) = self.0.split_last() else {
            return;
        };
        let parent = (parents.iter()).try_fold(tree, |at, key| at.as_object_mut()?.get_mut(key));
        if let Some(keys) = parent.and_then(Value::as_object_mut) {
            keys.shift_remove(last);
        }
    }
}

impl fmt::Display for KeyPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.join("."))
    }
}

/// One file of a profile.
#[derive(Debug)]
pub(crate) struct ProfileFile<'a> {
    pub(crate) path: PathBuf,
    pub(crate) rules: &'a FileRules,
    /// EVY's copy for this launch.
    pub(crate) evys: String,
}

/// The files of one agent's profile, read, checked and written together.
#[derive(Debug)]
pub(crate) struct ProfileSet<'a> {
    /// The agent's name, for the owner.
    pub(crate) agent: &'a str,
    pub(crate) files: Vec<ProfileFile<'a>>,
}

/// A file as it was read, and as it must be.
struct Candidate {
    /// `None`: there was no file.
    read: Option<String>,
    tree: Value,
    changed: bool,
}

/// A file EVY wrote, before and after.
struct Changed {
    path: PathBuf,
    /// `None`: there was no file.
    was: Option<String>,
    now: Option<String>,
}

impl Changed {
    fn put_back(self) -> Result<()> {
        let path = &self.path;
        let shown = path.display();
        ensure!(
            read(path)? == self.now,
            "{shown} was edited since EVY changed it, so EVY did not put it back"
        );
        match self.was {
            None => std::fs::remove_file(path).with_context(|| format!("removing {shown}")),
            Some(was) if is_shared(path)? => write_atomic(path, was.as_bytes()),
            Some(was) => write_atomic_private(path, was.as_bytes()),
        }
    }
}

/// How an attempt to write a set ended.
enum Attempt<T> {
    Written(T),
    /// This file is not what the attempt read: someone edited it meanwhile.
    Edited(PathBuf),
}

impl ProfileSet<'_> {
    /// Applies the rule to every file. `check` gets the trees about to be written, in the order of
    /// the files, and what it returns is returned; when it fails, nothing is written. No file or
    /// folder of the set is a link by then, so it is also where to write what else goes in there.
    ///
    /// A file that someone edits meanwhile is read again, once.
    pub(crate) fn settle<T>(&self, check: impl Fn(&[Value]) -> Result<T>) -> Result<T> {
        if let Attempt::Written(checked) = self.attempt(&check)? {
            return Ok(checked);
        }
        match self.attempt(&check)? {
            Attempt::Written(checked) => Ok(checked),
            Attempt::Edited(path) => {
                let why = anyhow!("it was edited twice while EVY was about to write it");
                Err(self.unreadable(&path, &why))
            }
        }
    }

    /// Runs `write`, which settles the set, and returns what puts the files back as they were. When it
    /// fails, those it wrote are put back.
    pub(crate) fn undoable(&self, write: impl FnOnce() -> Result<()>) -> Result<PutBack> {
        let texts = || -> Result<Vec<_>> {
            (self.files.iter())
                .map(|file| read(&file.path).map_err(|why| self.unreadable(&file.path, &why)))
                .collect()
        };
        let before = texts()?;
        let written = write();
        let paths = self.files.iter().map(|file| file.path.clone());
        let changed: Vec<Changed> = (paths.zip(before).zip(texts()?))
            .filter(|((_, was), now)| was != now)
            .map(|((path, was), now)| Changed { path, was, now })
            .collect();
        let undo = move || changed.into_iter().try_for_each(Changed::put_back);
        match written {
            Ok(()) => Ok(Box::new(undo)),
            Err(error) => {
                undo().with_context(|| format!("{error:#}"))?;
                Err(error)
            }
        }
    }

    fn attempt<T>(&self, check: impl Fn(&[Value]) -> Result<T>) -> Result<Attempt<T>> {
        let candidates = self.load()?;
        let trees: Vec<Value> = candidates.iter().map(|c| c.tree.clone()).collect();
        let checked = check(&trees)?;
        Ok(match self.commit(&candidates)? {
            None => Attempt::Written(checked),
            Some(edited) => Attempt::Edited(edited),
        })
    }

    fn load(&self) -> Result<Vec<Candidate>> {
        (self.files.iter())
            .map(|file| (file.load()).map_err(|why| self.unreadable(&file.path, &why)))
            .collect()
    }

    /// Writes the files that changed. Returns a file that is not as it was read, before which it
    /// stops.
    fn commit(&self, candidates: &[Candidate]) -> Result<Option<PathBuf>> {
        let mut left: Vec<_> = self.files.iter().zip(candidates).collect();
        while !left.is_empty() {
            for (file, candidate) in &left {
                let now = read(&file.path).map_err(|why| self.unreadable(&file.path, &why))?;
                if now != candidate.read {
                    return Ok(Some(file.path.clone()));
                }
            }
            let (file, candidate) = left.remove(0);
            file.write(candidate)?;
        }
        Ok(None)
    }

    fn unreadable(&self, path: &Path, why: &anyhow::Error) -> anyhow::Error {
        let file = path.file_name().unwrap_or(path.as_os_str()).display();
        let agent = self.agent;
        anyhow!("{agent}'s {file} cannot be read: {why:#}. EVY left it unchanged.")
    }
}

impl ProfileFile<'_> {
    fn load(&self) -> Result<Candidate> {
        let evys = (self.rules.format.parse(&self.evys)).context("EVY's copy")?;
        for managed in &self.rules.managed {
            let there = managed.launches == Launches::Some || managed.path.get(&evys).is_some();
            ensure!(there, "EVY's copy has no {}", managed.path);
        }
        let read = read(&self.path)?;
        let mine = (read.as_deref())
            .map(|text| self.rules.format.parse(text))
            .transpose()?;
        // EVY sets only some fields in such a list, so it cannot make up the mapping around it.
        let lists = (self.rules.managed.iter())
            .filter(|managed| matches!(managed.owns, Owns::Fields { .. }));
        for list in lists {
            if let Some(at) = mine.as_ref().and_then(|mine| list.path.blocked_at(mine)) {
                bail!("the value at {at} is not a mapping");
            }
        }
        let tree = apply(mine.as_ref(), &evys, self.rules);
        Ok(Candidate {
            changed: mine.as_ref() != Some(&tree),
            read,
            tree,
        })
    }

    /// A file that is new is EVY's copy as it was rendered. One that only its owner could read
    /// stays that way.
    fn write(&self, candidate: &Candidate) -> Result<()> {
        let path = &self.path;
        let shared = candidate.read.is_some() && is_shared(path)?;
        if !candidate.changed {
            if self.rules.private && shared {
                let owner_only = std::fs::Permissions::from_mode(FILES.private_mode);
                std::fs::set_permissions(path, owner_only)
                    .with_context(|| format!("making {} owner-only", path.display()))?;
            }
            return Ok(());
        }
        let text = match candidate.read {
            None => self.evys.clone(),
            Some(_) => self.rules.format.write(&candidate.tree)?,
        };
        if self.rules.private || (candidate.read.is_some() && !shared) {
            write_atomic_private(path, text.as_bytes())
        } else {
            write_atomic(path, text.as_bytes())
        }
    }
}

/// Whether anyone but its owner may do something with the file.
fn is_shared(path: &Path) -> Result<bool> {
    let meta = (path.metadata()).with_context(|| format!("reading {}", path.display()))?;
    Ok(meta.permissions().mode() & 0o077 != 0)
}

/// The settings in the file at `path`, or `None` when there is none.
pub(crate) fn read_tree(path: &Path, format: Format) -> Result<Option<Value>> {
    let tree = read(path).and_then(|text| text.map(|text| format.parse(&text)).transpose());
    tree.with_context(|| format!("reading {}", path.display()))
}

/// The text of the file, or `None` when there is none. A link is refused, of the file or of its
/// folder: what it leads to may be the owner's own profile.
fn read(path: &Path) -> Result<Option<String>> {
    let mut found = None;
    for at in path.parent().into_iter().chain([path]) {
        found = match at.symlink_metadata() {
            Ok(meta) => Some(meta),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let linked = found.as_ref().is_some_and(std::fs::Metadata::is_symlink);
        ensure!(!linked, "it is behind a symbolic link");
    }
    let Some(file) = found else {
        return Ok(None);
    };
    ensure!(file.is_file(), "it is not a regular file");
    Ok(Some(std::fs::read_to_string(path)?))
}

impl Format {
    fn parse(self, text: &str) -> Result<Value> {
        let tree: Value = match self {
            Format::Text | Format::Env => return Ok(text.into()),
            Format::Json => serde_json::from_str(text)?,
            // An error that quotes the file could show a credential in it.
            Format::Yaml => serde_saphyr::from_str_with_options(
                text,
                serde_saphyr::options! { with_snippet: false },
            )?,
        };
        ensure!(tree.is_object(), "it does not hold a mapping of settings");
        Ok(tree)
    }

    fn write(self, tree: &Value) -> Result<String> {
        Ok(match self {
            Format::Text | Format::Env => {
                tree.as_str().context("a text file holds text")?.to_owned()
            }
            Format::Json => serde_json::to_string_pretty(tree)?,
            Format::Yaml => serde_saphyr::to_string(tree)?,
        })
    }
}

#[cfg(test)]
mod tests;
