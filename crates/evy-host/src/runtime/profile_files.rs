//! What EVY does to a profile file that exists: it sets the values it must own, adds a required
//! setting that is absent, and leaves the rest as it is.
//!
//! The rule works on trees, for JSON and YAML alike. It knows neither Pi nor Hermes: what EVY owns
//! in each of their files is data (`config/runtimes/profile-rules.json`).

use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Map, Value};

/// The last part of a path that stands for every name EVY owns there.
const ANY_NAME: &str = "*";

/// What EVY owns in one file.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileRules {
    pub format: Format,
    /// Only the owner may read it.
    pub private: bool,
    /// Set from EVY's copy at every launch.
    pub managed: Vec<Managed>,
    /// Added from EVY's copy when absent.
    pub required: Vec<KeyPath>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    Json,
    Yaml,
    /// One value: the whole text.
    Text,
}

/// The names of the keys that lead to a value, written `a.b.c`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct KeyPath(Vec<String>);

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
pub struct Managed {
    pub path: KeyPath,
    pub launches: Launches,
    pub owns: Owns,
}

/// Which launches EVY's copy has the value in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Launches {
    All,
    Some,
}

/// How much of the value at its path is EVY's. The entries are every one EVY can own, so that it
/// can take out one this launch does not have with no record of what it wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Owns {
    Whole,
    /// Those of a list. One that starts with `*` stands for every text that ends like it.
    Entries(Vec<String>),
    /// The keys of a mapping.
    Names(Vec<String>),
}

/// [`Managed`] as it is written: a path that ends in `.*` names the keys of a mapping.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedRule {
    path: String,
    launches: Launches,
    entries: Option<Vec<String>>,
}

impl TryFrom<ManagedRule> for Managed {
    type Error = anyhow::Error;

    fn try_from(rule: ManagedRule) -> Result<Managed> {
        let mapping = (rule.path.strip_suffix(ANY_NAME)).and_then(|path| path.strip_suffix('.'));
        let (path, owns) = match (mapping, rule.entries) {
            (Some(path), Some(names)) => (path.to_owned(), Owns::Names(names)),
            (None, Some(entries)) => (rule.path, Owns::Entries(entries)),
            // Without the names, the path is refused for its last part.
            (_, None) => (rule.path, Owns::Whole),
        };
        Ok(Managed {
            path: path.try_into()?,
            launches: rule.launches,
            owns,
        })
    }
}

/// The file `mine` as it must be for this launch, or EVY's copy when there is no file.
pub fn apply(mine: Option<&Value>, evys: &Value, rules: &FileRules) -> Value {
    let Some(mine) = mine else {
        return evys.clone();
    };
    let mut tree = mine.clone();
    for managed in &rules.managed {
        managed.set(&mut tree, evys);
    }
    for path in &rules.required {
        if path.is_absent(&tree)
            && let Some(value) = path.get(evys)
        {
            path.put(&mut tree, value.clone());
        }
    }
    tree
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

    pub fn get<'a>(&self, tree: &'a Value) -> Option<&'a Value> {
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

#[cfg(test)]
mod tests;
