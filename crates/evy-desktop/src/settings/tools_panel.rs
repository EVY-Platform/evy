//! Every text of the Tools panel: the `tools_panel` section of `config/desktop.json`. Templates
//! name their placeholders in braces.

use std::collections::BTreeMap;

use anyhow::{Context as _, Result, ensure};
use evy_contracts::answers::{Layer, Source};
use evy_contracts::installs::ToolAction;
use evy_contracts::placeholders;
use serde::Deserialize;

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolsPanelSettings {
    /// Of the panel and of the sidebar's button.
    pub title: String,
    pub check: String,
    /// `{ago}`.
    pub last_checked: String,
    pub not_checked: String,
    /// What a tool is for, by the names of the purposes in `config/dependencies.json`.
    pub purposes: BTreeMap<String, String>,
    /// What a tool without a purpose is for.
    pub needed_by_others: String,
    /// `{version}`.
    pub version: String,
    pub sources: SourceTexts,
    pub updates: UpdateTexts,
    pub activities: ActivityTexts,
    pub actions: ActionTexts,
    pub model: ModelTexts,
    pub answers: AnswersTexts,
    pub accounts: AccountTexts,
}

/// The section of my Google account. Its Remove, Confirm and Cancel are those of [`ActionTexts`].
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountTexts {
    pub title: String,
    pub purpose: String,
    pub signed_out: String,
    /// Shown while a sign-in is under way.
    pub signing_in: String,
    pub connect: String,
    /// The button in place of `connect` while an account is connected.
    pub connect_another: String,
    /// The button in place of `connect` while a sign-in is under way.
    pub open_again: String,
}

/// The section that says what answers each use of a model, below that of the model.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnswersTexts {
    pub title: String,
    /// `{model}`: the Claude that answers.
    pub about: String,
    pub uses: BTreeMap<Layer, UseTexts>,
    pub sources: BTreeMap<Source, String>,
    /// `{variable}`.
    pub set_by: String,
    /// `{source}`.
    pub checking: String,
    /// `{source}`, and the `{step}` of a check that takes long.
    pub step: String,
    /// `{source}` and the `{reason}`, which has no full stop.
    pub failed: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UseTexts {
    pub name: String,
    /// What it does, and what Claude gets of it.
    pub gets: String,
}

impl AnswersTexts {
    fn validate(&self) -> Result<()> {
        ensure!(!self.title.is_empty(), "the answers title is empty");
        for layer in Layer::ALL {
            let texts = self.uses.get(&layer);
            let said = texts.is_some_and(|of| !of.name.is_empty() && !of.gets.is_empty());
            ensure!(said, "the answers have no texts for {}", layer.as_str());
        }
        for source in Source::ALL {
            let said = self
                .sources
                .get(&source)
                .is_some_and(|text| !text.is_empty());
            ensure!(said, "the answers have no name for {}", source.as_str());
        }
        let templates: [(&str, &String, &[&str]); 4] = [
            ("about", &self.about, &["model"]),
            ("set by", &self.set_by, &["variable"]),
            ("checking", &self.checking, &["source"]),
            ("failed", &self.failed, &["source", "reason"]),
        ];
        for (what, template, names) in templates {
            placeholders(template, names).with_context(|| format!("the answers {what} text"))?;
        }
        Ok(())
    }
}

/// The section of the model, above the tools.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelTexts {
    pub title: String,
    /// `{model}` and `{address}`: what EVY calls.
    pub evys: String,
    /// `{agent}` and `{model}`: the profile of one agent names another.
    pub one: String,
    /// `{model}`: the profiles of both name it.
    pub both: String,
    /// `{model}`, on this computer.
    pub own_copy: String,
    /// `{model}`, on another computer.
    pub own_model: String,
    /// The button that puts EVY's in both profiles.
    pub use_evys: String,
    /// `{model}`: in place of EVY's, when I chose it for the chat.
    pub chosen: String,
    /// `{model}`: the button that puts it in both profiles.
    pub use_chosen: String,
    pub choose: ChooseTexts,
}

/// The form that chooses another address and model.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChooseTexts {
    /// The buttons that open and close it.
    pub open: String,
    pub close: String,
    /// Above the box I type it in.
    pub address: String,
    /// `{address}` and the `{variable}` that sets it, in place of the box.
    pub address_set: String,
    /// `{model}` and the `{variable}` that sets it, in place of the list.
    pub model_set: String,
    /// The button that asks the address for its models.
    pub list: String,
    /// `{address}`.
    pub asking: String,
    /// `{address}`, whose list is empty.
    pub none: String,
    /// `{model}`, in the list.
    pub default: String,
    /// What a model on another computer gets to see. `{host}`: its name.
    pub sent_there: String,
    pub measured: String,
    /// The button that starts a change.
    pub check: String,
    /// `{model}` and `{address}`, while the full check runs.
    pub checking: String,
    /// `{model}`, `{address}` and the `{reason}`, which has no full stop.
    pub failed: String,
    /// Before what each profile names now.
    pub replaces: String,
    /// In its place when I chose `{model}` for the chat.
    pub keeps: String,
    /// `{agent}`, `{model}` and `{address}`.
    pub uses_at: String,
    /// `{agent}`, `{model}` and `{provider}`: its profile names no address.
    pub uses_of: String,
    /// `{agent}`, after the other one.
    pub uses_the_same: String,
    pub confirm: String,
    pub cancel: String,
}

impl ChooseTexts {
    fn validate(&self) -> Result<()> {
        let texts = [
            ("open", &self.open),
            ("close", &self.close),
            ("address", &self.address),
            ("list", &self.list),
            ("measured", &self.measured),
            ("check", &self.check),
            ("replaces", &self.replaces),
            ("confirm", &self.confirm),
            ("cancel", &self.cancel),
        ];
        for (what, text) in texts {
            ensure!(!text.is_empty(), "the model form {what} text is empty");
        }
        let pair = &["model", "address"];
        let templates: [(&str, &String, &[&str]); 11] = [
            ("address set", &self.address_set, &["address", "variable"]),
            ("model set", &self.model_set, &["model", "variable"]),
            ("asking", &self.asking, &["address"]),
            ("none", &self.none, &["address"]),
            ("default", &self.default, &["model"]),
            ("sent there", &self.sent_there, &["host"]),
            ("checking", &self.checking, pair),
            ("failed", &self.failed, &["model", "address", "reason"]),
            ("uses at", &self.uses_at, &["agent", "model", "address"]),
            ("uses of", &self.uses_of, &["agent", "model", "provider"]),
            ("uses the same", &self.uses_the_same, &["agent"]),
        ];
        for (what, template, names) in templates {
            placeholders(template, names).with_context(|| format!("the model form {what} text"))?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceTexts {
    pub found: String,
    pub installed_by_evy: String,
    /// The tool is not on this computer.
    pub none: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateTexts {
    pub up_to_date: String,
    /// `{latest}`.
    pub available: String,
    /// `{latest}`, and `{agent}`: EVY does not use the agent that needs it.
    pub waits: String,
    /// `{latest}` and `{reason}`, which has no full stop.
    pub not_by_evy: String,
    pub mine: String,
    pub unknown: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityTexts {
    pub waiting: String,
    pub checking: String,
    /// `{step}`.
    pub installing: String,
    /// `{step}`.
    pub updating: String,
    /// `{step}`.
    pub going_back: String,
    pub removing: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionTexts {
    pub install: String,
    pub update: String,
    pub remove: String,
    pub confirm_remove: String,
    pub cancel: String,
}

impl ActionTexts {
    pub fn of(&self, action: ToolAction) -> &str {
        match action {
            ToolAction::Install => &self.install,
            ToolAction::Update => &self.update,
            ToolAction::Remove => &self.remove,
        }
    }
}

impl ToolsPanelSettings {
    pub(super) fn validate(&self) -> Result<()> {
        let (updates, activities, actions) = (&self.updates, &self.activities, &self.actions);
        let accounts = &self.accounts;
        let texts = [
            ("title", &self.title),
            ("check", &self.check),
            ("not checked", &self.not_checked),
            ("needed by others", &self.needed_by_others),
            ("source found", &self.sources.found),
            ("source installed by EVY", &self.sources.installed_by_evy),
            ("source none", &self.sources.none),
            ("update up to date", &updates.up_to_date),
            ("update unknown", &updates.unknown),
            ("update of mine", &updates.mine),
            ("activity waiting", &activities.waiting),
            ("activity checking", &activities.checking),
            ("activity removing", &activities.removing),
            ("action install", &actions.install),
            ("action update", &actions.update),
            ("action remove", &actions.remove),
            ("action confirm remove", &actions.confirm_remove),
            ("action cancel", &actions.cancel),
            ("model title", &self.model.title),
            ("model button", &self.model.use_evys),
            ("account title", &accounts.title),
            ("account purpose", &accounts.purpose),
            ("account signed out", &accounts.signed_out),
            ("account signing in", &accounts.signing_in),
            ("account connect", &accounts.connect),
            ("account connect another", &accounts.connect_another),
            ("account open again", &accounts.open_again),
        ];
        for (what, text) in texts {
            ensure!(!text.is_empty(), "the tools panel {what} text is empty");
        }
        for (purpose, text) in &self.purposes {
            ensure!(
                !text.is_empty(),
                "the tools panel purpose {purpose} text is empty"
            );
        }
        let templates: [(&str, &String, &[&str]); 13] = [
            ("last checked", &self.last_checked, &["ago"]),
            ("version", &self.version, &["version"]),
            ("update available", &updates.available, &["latest"]),
            ("update that waits", &updates.waits, &["latest", "agent"]),
            (
                "update not by EVY",
                &updates.not_by_evy,
                &["latest", "reason"],
            ),
            ("activity installing", &activities.installing, &["step"]),
            ("activity updating", &activities.updating, &["step"]),
            ("activity going back", &activities.going_back, &["step"]),
            ("model", &self.model.evys, &["model", "address"]),
            ("model of one", &self.model.one, &["agent", "model"]),
            ("model of both", &self.model.both, &["model"]),
            ("model copy", &self.model.own_copy, &["model"]),
            ("model elsewhere", &self.model.own_model, &["model"]),
        ];
        for (what, template, names) in templates {
            placeholders(template, names)
                .with_context(|| format!("the tools panel {what} text"))?;
        }
        self.model.choose.validate()?;
        self.answers.validate()
    }
}
