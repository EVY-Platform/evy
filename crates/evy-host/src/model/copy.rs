//! EVY's own copy of the model, which carries the context that every call needs: an agent that cannot
//! ask for a size gets it from the model itself. The copy shares the files of the model it is made from.
//!
//! A name proves nothing. A model is EVY's only while its name and its digest are the ones EVY saved
//! when it made or downloaded it. Any other is mine: EVY reads it, and never makes or downloads one
//! over it.

use anyhow::{Context as _, Result, bail};
use evy_contracts::OLLAMA;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::Worker;
use super::answers::{Refusal, ShowResponse, TagsResponse, same_model};
use crate::config::Component;
use crate::config::defaults::MODEL;
use crate::store::{Store, settings_keys};

/// A model as it was when EVY made or downloaded it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Mark {
    pub(super) name: String,
    pub(super) digest: String,
}

/// A copy EVY made, and what it was made from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Copied {
    copy: Mark,
    from: Mark,
}

impl Mark {
    /// The model called `name`, as the server lists it now.
    fn of(name: &str, tags: &TagsResponse) -> Option<Mark> {
        Some(Mark {
            name: name.to_owned(),
            digest: tags.find(name)?.digest.clone()?,
        })
    }

    fn is_there(&self, tags: &TagsResponse) -> bool {
        Mark::of(&self.name, tags).as_ref() == Some(self)
    }
}

/// What the store has under `key`: nothing, when EVY never saved there.
fn saved<T: DeserializeOwned>(store: &Store, key: &str) -> Result<Vec<T>> {
    let Some(text) = store.get_setting(key)? else {
        return Ok(Vec::new());
    };
    serde_json::from_str(&text).with_context(|| format!("reading the setting {key}"))
}

/// The copies EVY made, the last one at the end.
fn copies(store: &Store) -> Result<Vec<Copied>> {
    saved(store, settings_keys::model_copies())
}

/// The name of the last copy EVY made of `base`.
pub(crate) fn last_name(store: &Store, base: &str) -> Result<Option<String>> {
    let mut made = copies(store)?.into_iter();
    let last = made.rfind(|made| same_model(&made.from.name, base));
    Ok(last.map(|made| made.copy.name))
}

/// The names of the copies EVY made.
pub(crate) fn names(store: &Store) -> Result<Vec<String>> {
    let made = copies(store)?.into_iter();
    Ok(made.map(|made| made.copy.name).collect())
}

/// The first name for a copy of `base` that no model on the server has.
fn vacant_name(base: &str, tags: &TagsResponse) -> String {
    let prefix = &MODEL.model.copy_prefix;
    let mut name = format!("{prefix}{base}");
    let mut number = 2;
    while tags.find(&name).is_some() {
        name = format!("{prefix}{number}-{base}");
        number += 1;
    }
    name
}

impl Worker {
    pub(super) async fn tags(&self) -> Result<TagsResponse> {
        let tags = self.get_json(OLLAMA.paths.tags).await;
        tags.context("listing the models")
    }

    async fn ask<T: DeserializeOwned>(&self, path: &str, body: &serde_json::Value) -> Result<T> {
        let asked = async {
            let response = self.http.post(self.url(path)).json(body).send().await?;
            let status = response.status();
            Ok::<_, reqwest::Error>((status, response.bytes().await?))
        };
        let (status, answer) = asked.await.with_context(|| format!("POST {path}"))?;
        if !status.is_success() {
            let said = serde_json::from_slice::<Refusal>(&answer);
            bail!(said.map_or_else(|_| status.to_string(), |said| said.error));
        }
        serde_json::from_slice(&answer).with_context(|| format!("parsing POST {path}"))
    }

    /// Makes sure that EVY's copy of the model is there with the context of the settings, and returns
    /// it. `again`: it is made anew, whatever is there of EVY's.
    pub(super) async fn ensure_copy(&self, again: bool) -> Result<Mark> {
        let (base, context) = (&self.config.model, self.config.context_length);
        let tags = self.tags().await?;
        let from = Mark::of(base, &tags).with_context(|| format!("{base} has no digest"))?;
        let mut copies = copies(&self.tool.store)?;
        let known = (copies.iter().rev())
            .find(|made| same_model(&made.from.name, base) && made.copy.is_there(&tags));
        if let Some(made) = known
            && made.from == from
            && !again
        {
            let ask = json!({ "model": made.copy.name });
            let shown: ShowResponse = self.ask(OLLAMA.paths.show, &ask).await?;
            if shown.context() == Some(context) {
                return Ok(made.copy.clone());
            }
        }
        let name = known.map_or_else(|| vacant_name(base, &tags), |made| made.copy.name.clone());
        let recipe = json!({
            "model": name,
            "from": base,
            "parameters": { "num_ctx": context },
            "stream": false,
        });
        let _: serde_json::Value = self.ask(OLLAMA.paths.create, &recipe).await?;
        let copy = Mark::of(&name, &self.tags().await?).context("it is not there after that")?;
        self.log.info(
            Component::Model,
            format!("made {name} from {base}, with a context of {context}"),
        );
        copies.retain(|made| made.copy.name != name);
        copies.push(Copied {
            copy: copy.clone(),
            from,
        });
        self.save(settings_keys::model_copies(), &copies)?;
        Ok(copy)
    }

    /// EVY downloaded the model that `tags` list, and it did not change since.
    pub(super) fn downloaded(&self, tags: &TagsResponse) -> Result<bool> {
        let key = settings_keys::model_downloads();
        let downloads: Vec<Mark> = saved(&self.tool.store, key)?;
        let base = &self.config.model;
        Ok((downloads.iter()).any(|mark| same_model(&mark.name, base) && mark.is_there(tags)))
    }

    /// Remembers that EVY downloaded the model as `tags` list it.
    pub(super) fn remember_download(&self, tags: &TagsResponse) -> Result<()> {
        let base = &self.config.model;
        let mark = Mark::of(base, tags).with_context(|| format!("{base} has no digest"))?;
        let key = settings_keys::model_downloads();
        let mut downloads: Vec<Mark> = saved(&self.tool.store, key)?;
        downloads.retain(|download| download.name != mark.name);
        downloads.push(mark);
        self.save(key, &downloads)
    }

    /// Saves `marks`. A failure of the database is the engine's, which stops for it.
    fn save<T: Serialize>(&self, key: &str, marks: &[T]) -> Result<()> {
        let written = serde_json::to_string(marks)?;
        let saved = self.tool.store.set_setting(key, &written);
        saved.inspect_err(|e| self.tool.store_failed(e))
    }
}
