//! What intent extraction and page naming send the local model and accept back:
//! `config/contracts/intent.json` and `config/contracts/page-subject.json`, the versioned
//! prompts and reply schemas.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use anyhow::{Result, bail, ensure};
use evy_contracts::{load, placeholders, wire_name};
use serde::{Deserialize, Serialize};

use crate::engine::policy::table::{Kind, PERMISSIONS};

/// What a [`Constraint`] limits. `Other` is a condition the host cannot check, which therefore
/// covers nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Term {
    /// The most the owner agreed to pay, as a plain decimal.
    AmountLimit,
    Currency,
    Recurrence,
    Other,
}

impl Term {
    pub(crate) const ALL: [Term; 4] = [
        Term::AmountLimit,
        Term::Currency,
        Term::Recurrence,
        Term::Other,
    ];
}

const PAGE_SUBJECT_JSON: &str = include_str!("../../../../../config/contracts/page-subject.json");
const INTENT_JSON: &str = include_str!("../../../../../config/contracts/intent.json");
pub(crate) static INTENT: LazyLock<IntentContract> = LazyLock::new(|| {
    load(
        ("config/contracts/intent.json", INTENT_JSON),
        IntentContract::validate,
    )
});

pub(crate) static PAGE_SUBJECT: LazyLock<PageSubjectContract> = LazyLock::new(|| {
    load(
        ("config/contracts/page-subject.json", PAGE_SUBJECT_JSON),
        PageSubjectContract::validate,
    )
});

/// `config/contracts/intent.json`: the versioned prompt and response schema of local intent
/// extraction. The schema is sent to Ollama as is, so it must name exactly the kinds, verbs and
/// terms the host understands.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IntentContract {
    pub prompt_version: String,
    pub schema_version: String,
    pub stream: bool,
    pub think: bool,
    pub options: IntentOptions,
    pub roles: IntentRoles,
    /// The system prompt, one line per entry.
    pub system: Vec<String>,
    pub user: IntentUser,
    /// The unresolved choice reported when the owner's message does not fit the budget.
    pub over_budget: String,
    pub matching: IntentMatching,
    /// The JSON schema of a reply, sent as Ollama's `format`.
    pub schema: serde_json::Value,
}

/// How the host reads the exclusions of a reply. The model is not sent these.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IntentMatching {
    /// Words that join others or name a sort of thing ("to", "licence"): two names that share
    /// only these are not alike.
    pub undistinguishing_words: BTreeSet<String>,
    /// What an exclusion's evidence has at least one of, as [`spoken`] writes it: words that
    /// forbid, or that keep something for the owner to do.
    pub forbidding_phrases: BTreeSet<String>,
}

/// The words of `text` in lower case, one space apart, with contractions whole ("don't").
pub(super) fn spoken(text: &str) -> String {
    let text = text.to_lowercase().replace('’', "'");
    let words: Vec<_> = (text.split(|c: char| !c.is_alphanumeric() && c != '\''))
        .map(|word| word.trim_matches('\''))
        .filter(|word| !word.is_empty())
        .collect();
    words.join(" ")
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IntentOptions {
    pub temperature: f64,
    /// Context the model is loaded with: a request that could exceed it is never sent.
    pub num_ctx: u64,
    /// Most tokens of one reply.
    pub num_predict: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IntentRoles {
    pub system: String,
    pub user: String,
}

/// How the user turn is laid out: the owner's message, what the owner quoted and a fixed closing
/// section, joined by `separator`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IntentUser {
    pub separator: String,
    pub message: String,
    pub quoted: String,
    pub quoted_item: String,
    /// The prompt explains selected items, which EVY never sends: this says there are none.
    pub no_selections: String,
    /// An empty list.
    pub none: String,
}

/// What each of the host's questions sends the local model: a fresh, tool-free chat with its
/// contract's system prompt and reply schema. The contracts stay apart.
pub(crate) struct Chat<'a> {
    pub roles: &'a IntentRoles,
    pub system: &'a [String],
    pub stream: bool,
    pub think: bool,
    pub schema: &'a serde_json::Value,
    pub options: &'a IntentOptions,
}

impl Chat<'_> {
    /// What every contract holds to, with their `versions`; `task` names the call in errors.
    pub(super) fn validate(&self, task: &str, versions: [&str; 2]) -> Result<()> {
        ensure!(
            versions.iter().all(|version| !version.trim().is_empty()),
            "the prompt and schema need versions"
        );
        ensure!(!self.stream, "{task} must not stream");
        ensure!(
            self.options.temperature == 0.0,
            "{task} must run at temperature zero"
        );
        ensure!(
            self.options.num_predict > 0 && self.options.num_predict < self.options.num_ctx,
            "a reply must fit the context"
        );
        ensure!(!self.system.is_empty(), "no system prompt");
        Ok(())
    }

    pub(super) fn schema_enum(&self, pointer: &str) -> Result<BTreeSet<String>> {
        let values = self.schema.pointer(pointer).and_then(|v| v.as_array());
        let Some(values) = values else {
            bail!("the schema has no enum at {pointer}");
        };
        values
            .iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect::<Option<_>>()
            .ok_or_else(|| anyhow::anyhow!("the schema enum at {pointer} is not strings"))
    }
}

impl IntentContract {
    pub(crate) fn chat(&self) -> Chat<'_> {
        Chat {
            roles: &self.roles,
            system: &self.system,
            stream: self.stream,
            think: self.think,
            schema: &self.schema,
            options: &self.options,
        }
    }

    fn validate(&self) -> Result<()> {
        let chat = self.chat();
        chat.validate("extraction", [&self.prompt_version, &self.schema_version])?;
        ensure!(!self.over_budget.trim().is_empty(), "over_budget is empty");
        let phrases = &self.matching.forbidding_phrases;
        ensure!(
            !phrases.is_empty() && phrases.iter().all(|p| !p.is_empty() && spoken(p) == *p),
            "forbidding phrases must be lowercase words one space apart"
        );
        let u = &self.user;
        placeholders(&u.message, &["text"])?;
        placeholders(&u.quoted_item, &["text"])?;
        placeholders(&u.quoted, &["items"])?;
        placeholders(&u.no_selections, &[])?;
        let request = "/properties/requests/items/properties";
        let kinds = chat.schema_enum(&format!("{request}/kind/enum"))?;
        ensure!(
            kinds == Kind::ALL.iter().map(wire_name).collect(),
            "the intent schema must offer exactly the permission kinds"
        );
        let verbs = chat.schema_enum(&format!("{request}/operation/enum"))?;
        ensure!(
            verbs.iter().eq(PERMISSIONS.intent.operations.keys()),
            "the intent schema must offer exactly the verbs of permissions.json"
        );
        let terms = chat.schema_enum("/properties/constraints/items/properties/term/enum")?;
        ensure!(
            terms == Term::ALL.iter().map(wire_name).collect(),
            "the intent schema must offer exactly the constraint terms"
        );
        Ok(())
    }
}

/// `config/contracts/page-subject.json`: the versioned prompt and response schema with which
/// the local model names what a web page is about, from its address and title. The schema
/// offers exactly the permission categories and the unknown word.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageSubjectContract {
    pub prompt_version: String,
    pub schema_version: String,
    pub stream: bool,
    pub think: bool,
    /// The context is intent extraction's, so this never reloads the shared model.
    #[serde(deserialize_with = "options_in_shared_context")]
    pub options: IntentOptions,
    pub roles: IntentRoles,
    pub system: Vec<String>,
    pub user: PageSubjectUser,
    pub schema: serde_json::Value,
}

/// A contract's own options in the context intent extraction loads the model with.
pub(super) fn options_in_shared_context<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<IntentOptions, D::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Own {
        temperature: f64,
        num_predict: u64,
    }
    let own = Own::deserialize(d)?;
    Ok(IntentOptions {
        temperature: own.temperature,
        num_ctx: INTENT.options.num_ctx,
        num_predict: own.num_predict,
    })
}

/// How the user turn is laid out: the address line, then the title line.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageSubjectUser {
    pub address: String,
    pub title: String,
    pub no_title: String,
    pub separator: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageSubjectReply {
    pub subject: String,
}

impl PageSubjectContract {
    pub(crate) fn chat(&self) -> Chat<'_> {
        Chat {
            roles: &self.roles,
            system: &self.system,
            stream: self.stream,
            think: self.think,
            schema: &self.schema,
            options: &self.options,
        }
    }

    fn validate(&self) -> Result<()> {
        let chat = self.chat();
        chat.validate("naming", [&self.prompt_version, &self.schema_version])?;
        placeholders(&self.user.address, &["address"])?;
        placeholders(&self.user.title, &["title"])?;
        ensure!(
            chat.schema_enum("/properties/subject/enum")? == PERMISSIONS.vocabulary.subjects(),
            "the page subject schema must offer exactly the categories and the unknown word"
        );
        Ok(())
    }
}
