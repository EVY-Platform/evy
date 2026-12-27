//! What the app sees of EVY's model, and of the one the agents use.

use std::collections::BTreeMap;

use evy_contracts::answers::{Choice, Layer, Source};
use evy_contracts::model_failure::ModelFailure;
use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use serde::{Deserialize, Serialize};

use crate::config::endpoints::{OllamaManagement, OllamaOrigin};
use crate::config::{ModelSettings, SetBy, Settings};

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ModelStatus {
    /// e.g. `http://127.0.0.1:11434`.
    pub endpoint: String,
    pub state: ModelState,
    /// True when this host started `ollama serve` itself (EVY stops it only to update it).
    pub managed: bool,
    /// From `/api/version`.
    pub version: Option<String>,
    /// e.g. `qwen3.5:9b-mlx`.
    pub model: String,
    /// Whether the model is loaded (from `/api/ps`).
    pub loaded: bool,
    /// Runner reported by `/api/ps`, e.g. `mlx`.
    pub runner: Option<String>,
    /// Served context length reported by `/api/ps`.
    pub context_length: Option<u64>,
    /// The server is on this computer: EVY installs it, starts it and downloads into it. It changes
    /// nothing on another computer.
    pub local: bool,
}

impl ModelStatus {
    pub fn new(origin: &OllamaOrigin, model: impl Into<String>) -> Self {
        ModelStatus {
            endpoint: origin.base(),
            local: origin.management() == OllamaManagement::Local,
            state: ModelState::Checking,
            managed: false,
            version: None,
            model: model.into(),
            loaded: false,
            runner: None,
            context_length: None,
        }
    }

    pub fn for_settings(settings: &Settings) -> Self {
        let model = settings.model();
        ModelStatus::new(model.ollama(), model.id())
    }
}

impl Default for ModelStatus {
    fn default() -> Self {
        ModelStatus::for_settings(&Settings::defaults())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum ModelState {
    #[default]
    Checking,
    /// Ollama is nowhere on this computer, and its official installer runs. `step` is what it does
    /// now, e.g. "downloading".
    Installing {
        step: String,
    },
    /// Its program is updated: nothing answers until that is done.
    Updating {
        step: String,
    },
    /// Spawned `ollama serve`, waiting for `/api/version`.
    Starting,
    /// `POST /api/pull` in progress (`status` is Ollama's own status text).
    Pulling {
        status: String,
        completed: Option<u64>,
        total: Option<u64>,
    },
    Ready,
    /// The app still opens.
    Failed(ModelFailure),
}

/// A model and the server it is on. `Default`: no engine said which yet.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ModelPair {
    pub address: String,
    /// The one EVY makes its copy of, when the server is on this computer.
    pub model: String,
}

/// Which model the agents use, and whether I can give them EVY's now.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize)]
pub struct ModelUse {
    /// What EVY uses.
    pub pair: ModelPair,
    pub set_by: SetBy,
    /// The model I chose for the chat, when that is not the one of `pair`.
    pub chat: Option<String>,
    /// What the profile of each agent names, as last read, with the address of its server. An agent
    /// without a profile is not here.
    pub profiles: BTreeMap<RuntimeKind, ModelBinding>,
    /// The agents whose profile names another model than EVY's, or than `chat`, each with what it names.
    pub others: BTreeMap<RuntimeKind, ModelBinding>,
    /// Why [`Command::UseEvysModel`](super::Command::UseEvysModel) is refused now, in the words I
    /// read. `None`: it is not.
    pub no_change: Option<String>,
    /// Why the last change was not made.
    pub failed: Option<String>,
    /// The models at the address I named last.
    pub listed: Option<ListedModels>,
    /// The pair I chose, until it is used.
    pub change: Option<PairChange>,
    /// Why [`Command::ChangeModel`](super::Command::ChangeModel) is refused now, in the words I read.
    pub no_pair_change: Option<String>,
}

/// What I asked with [`Command::ListModels`](super::Command::ListModels).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ListedModels {
    /// The address as I typed it.
    pub asked: String,
    /// The one EVY asks, and uses if I choose it.
    pub address: String,
    /// The host in `address`, when that is another computer: what a model there is asked leaves this one.
    pub elsewhere: Option<String>,
    pub found: Found,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Found {
    Asking,
    Models {
        models: Vec<String>,
        /// The ones that are EVY's default on this or another computer.
        defaults: Vec<String>,
        /// The one to choose, unless I say otherwise.
        proposed: Option<String>,
    },
    /// Why there is no list.
    Failed(String),
}

/// A change to `pair`. EVY checks it while `failed` is `None`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PairChange {
    pub pair: ModelPair,
    /// Why it is not used.
    pub failed: Option<String>,
}

/// Where each use of a model gets its answers, and whether I can change that now.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize)]
pub struct Sources {
    /// Empty when there is no choice: a release build has only the local model.
    pub choices: BTreeMap<Layer, Choice>,
    /// What answers where I chose Claude.
    pub claude_model: String,
    /// The change I asked for, until it is made.
    pub change: Option<SourceChange>,
    /// Why [`Command::ChooseSource`](super::Command::ChooseSource) is refused now, in the words I read.
    pub no_change: Option<String>,
}

/// A change of one use to `source`. EVY checks it while `failed` is `None`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SourceChange {
    pub layer: Layer,
    pub source: Source,
    /// What the check does now, when that takes long.
    pub step: Option<String>,
    /// Why it was not made.
    pub failed: Option<String>,
}

impl Sources {
    /// EVY uses the choices of `model` from now on.
    pub(crate) fn show(&mut self, model: &ModelSettings) {
        let layers = model.layers();
        if layers.allows_claude() {
            self.choices.clone_from(layers.choices());
            layers.claude_model().clone_into(&mut self.claude_model);
        }
    }
}

impl ModelPair {
    pub(crate) fn of(model: &ModelSettings) -> ModelPair {
        ModelPair {
            address: model.ollama().base(),
            model: model.base().to_owned(),
        }
    }
}

impl ModelUse {
    /// EVY uses the pair of `model` from now on.
    pub(crate) fn show(&mut self, model: &ModelSettings) {
        self.pair = ModelPair::of(model);
        self.set_by = model.set_by();
        let layers = model.layers();
        let claude = layers.is_claude(Layer::Chat);
        self.chat = claude.then(|| layers.claude_model().to_owned());
    }
}
