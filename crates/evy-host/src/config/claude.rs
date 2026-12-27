//! Where each layer of EVY gets its answers: from the local model, or from Claude on the owner's own
//! subscription.
//!
//! Claude is for development on the owner's computer: a release build refuses it. A layer's choice
//! comes from its environment variable, else from `models.json` in the data folder, which the app
//! writes. A layer chosen in neither is local.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::LazyLock;

use anyhow::{Context as _, Result, bail};
use evy_contracts::answers::{Choice, Layer, Source};
use evy_contracts::embedded;
use evy_contracts::runtime_names::RuntimeKind;
use serde::{Deserialize, Serialize};

use super::data_dir::DataLayout;
use super::defaults::EnvTarget;
use super::environment::{self, Environment};
use crate::disk::write_atomic;

const CLAUDE_JSON: &str = include_str!("../../../../config/claude.json");

pub(crate) static CLAUDE: LazyLock<ClaudeResource> =
    LazyLock::new(|| embedded("config/claude.json", CLAUDE_JSON));

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClaudeResource {
    model: String,
    pub pi: PiClaude,
    pub hermes: HermesClaude,
    pub code: ClaudeCode,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PiClaude {
    pub provider: String,
    /// The protocol Pi writes in its session files.
    pub api: String,
    /// The owner's variables Claude Code needs to find its login, below Pi.
    pub pass: Vec<String>,
    pub bridge: PiBridge,
}

/// The Pi extension that is this provider: it hands the chat to Claude Code, which it brings with it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PiBridge {
    /// In `runtimes/pi/`: where it is installed.
    pub folder: String,
    /// Below it: what Pi loads.
    pub extension: String,
    /// Its settings file in Pi's agent folder.
    pub settings: String,
    /// Installs exactly what the lock file in the folder names, with the npm in `{node_bin}`.
    pub install: Vec<String>,
    /// Keeps the owner's own npm setup out: `{folder}` and `{cache}`.
    pub env: BTreeMap<String, String>,
    /// In the folder, while it installs.
    pub cache: String,
    /// In the folder: the digest of the lock file that is installed.
    pub record: String,
    /// What the status line says meanwhile.
    pub step: String,
    /// What I am told when it fails.
    pub failure: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HermesClaude {
    pub provider: String,
    /// Prints `signed_in` when the `{profile}` has a login of its own for `{provider}`.
    pub status: Vec<String>,
    pub signed_in: String,
    /// What the owner runs to sign the `{hermes}` whose `HERMES_HOME` is `{data}` in.
    pub sign_in: String,
}

/// Claude Code, which answers the host's own questions.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClaudeCode {
    pub program: String,
    /// Of one question without tools, settings or a saved session. The user turn is its input.
    pub args: Vec<String>,
    /// The owner's variables it needs to find its login.
    pub pass: Vec<String>,
    pub max_output_bytes: usize,
    pub plain: PlainClaude,
}

/// How Claude is asked the plain question of `config/model.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlainClaude {
    pub system: String,
    pub schema: serde_json::Value,
}

/// The variable that sets `layer`.
fn variable(layer: Layer) -> EnvTarget {
    match layer {
        Layer::Chat => EnvTarget::ChatModel,
        Layer::Permissions => EnvTarget::PermissionsModel,
        Layer::Steering => EnvTarget::SteeringModel,
    }
}

/// `models.json` of a data folder. What it leaves out is not chosen there.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claude_model: Option<String>,
    /// Every other key, so one that is no layer is an error.
    #[serde(flatten)]
    layers: BTreeMap<Layer, Source>,
}

impl Saved {
    fn read(data_dir: &Path) -> Result<Saved> {
        let path = DataLayout::new(data_dir).models_file();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Saved::default()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        serde_json::from_str(&text).with_context(|| format!("{} is not valid", path.display()))
    }
}

/// Saves my choice for `layer` in `models.json`, and leaves what else it says.
pub(crate) fn save(data_dir: &Path, layer: Layer, source: Source) -> Result<()> {
    let mut saved = Saved::read(data_dir)?;
    saved.layers.insert(layer, source);
    let text = serde_json::to_string_pretty(&saved)?;
    write_atomic(&DataLayout::new(data_dir).models_file(), text.as_bytes())
}

/// The choice of every layer, and the Claude model of those that chose Claude.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerModels {
    choices: BTreeMap<Layer, Choice>,
    claude_model: String,
    /// False in a release build.
    allows_claude: bool,
}

impl LayerModels {
    /// `allowed` is false in a release build.
    pub(super) fn resolve(
        env: &Environment,
        data_dir: Option<&Path>,
        allowed: bool,
    ) -> Result<LayerModels> {
        let saved = data_dir.map_or_else(|| Ok(Saved::default()), Saved::read)?;
        let mut choices = BTreeMap::new();
        for layer in Layer::ALL {
            let named = source(env, variable(layer))?;
            let saved = saved.layers.get(&layer).copied();
            let choice = Choice {
                source: named.or(saved).unwrap_or(Source::Local),
                set_by: named.map(|_| environment::name(variable(layer))),
            };
            choices.insert(layer, choice);
        }
        let claude_model = environment::model(env, EnvTarget::ClaudeModel)?
            .or(saved.claude_model)
            .unwrap_or_else(|| CLAUDE.model.clone());
        let models = LayerModels {
            choices,
            claude_model,
            allows_claude: allowed,
        };
        let claude: Vec<&str> = (Layer::ALL.into_iter())
            .filter(|layer| models.is_claude(*layer))
            .map(Layer::as_str)
            .collect();
        if !allowed && !claude.is_empty() {
            bail!(
                "only a development build of EVY uses Claude, and it is chosen for {} (by an EVY_*_MODEL variable or models.json in the data folder)",
                claude.join(", ")
            );
        }
        Ok(models)
    }

    /// The same choices, with `source` for `layer`.
    #[must_use]
    pub(crate) fn with(mut self, layer: Layer, source: Source) -> LayerModels {
        if let Some(choice) = self.choices.get_mut(&layer) {
            choice.source = source;
        }
        self
    }

    /// Every layer asks the local model.
    #[must_use]
    pub(crate) fn all_local(self) -> LayerModels {
        Layer::ALL
            .into_iter()
            .fold(self, |models, layer| models.with(layer, Source::Local))
    }

    pub(crate) fn choices(&self) -> &BTreeMap<Layer, Choice> {
        &self.choices
    }

    pub(crate) fn allows_claude(&self) -> bool {
        self.allows_claude
    }

    pub(crate) fn source(&self, layer: Layer) -> Source {
        self.choices
            .get(&layer)
            .map_or(Source::Local, |choice| choice.source)
    }

    pub fn is_claude(&self, layer: Layer) -> bool {
        self.source(layer) == Source::Claude
    }

    /// Whether Claude Code answers one of the host's own questions, or the chat of `agent`: Hermes
    /// reaches Claude by itself.
    pub(crate) fn use_claude_code(&self, agent: RuntimeKind) -> bool {
        (Layer::ALL.into_iter())
            .filter(|layer| self.is_claude(*layer))
            .any(|layer| layer != Layer::Chat || agent == RuntimeKind::Pi)
    }

    /// The choice for the chat in one word, which changes with it.
    pub(crate) fn chat_choice(&self) -> String {
        if self.is_claude(Layer::Chat) {
            format!("{}:{}", Source::Claude.as_str(), self.claude_model)
        } else {
            Source::Local.as_str().to_owned()
        }
    }

    pub fn claude_model(&self) -> &str {
        &self.claude_model
    }
}

fn source(env: &Environment, target: EnvTarget) -> Result<Option<Source>> {
    let Some((name, text)) = env.text(target)? else {
        return Ok(None);
    };
    let known = Source::ALL
        .into_iter()
        .find(|source| source.as_str() == text);
    match known {
        Some(source) => Ok(Some(source)),
        None => bail!(
            "{name} must be {} or {}",
            Source::Local.as_str(),
            Source::Claude.as_str()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(
        env: &[(&str, &str)],
        saved: Option<&str>,
        allowed: bool,
    ) -> Result<LayerModels, String> {
        let folder = tempfile::tempdir().unwrap();
        if let Some(saved) = saved {
            let path = DataLayout::new(folder.path()).models_file();
            std::fs::write(path, saved).unwrap();
        }
        let env = Environment::from_pairs(env.iter().copied());
        LayerModels::resolve(&env, Some(folder.path()), allowed).map_err(|e| format!("{e:#}"))
    }

    fn claude_of(models: &LayerModels) -> Vec<Layer> {
        let claude = |layer: &Layer| models.is_claude(*layer);
        Layer::ALL.into_iter().filter(claude).collect()
    }

    #[test]
    fn a_choice_is_saved_beside_the_others() {
        let folder = tempfile::tempdir().unwrap();
        let read = || {
            let env = Environment::from_pairs(std::iter::empty::<(&str, &str)>());
            LayerModels::resolve(&env, Some(folder.path()), true).unwrap()
        };
        save(folder.path(), Layer::Steering, Source::Claude).unwrap();
        assert_eq!(claude_of(&read()), [Layer::Steering]);
        let path = DataLayout::new(folder.path()).models_file();
        std::fs::write(&path, r#"{ "chat": "claude", "claude_model": "mine" }"#).unwrap();
        save(folder.path(), Layer::Permissions, Source::Claude).unwrap();
        save(folder.path(), Layer::Chat, Source::Local).unwrap();
        assert_eq!(claude_of(&read()), [Layer::Permissions]);
        assert_eq!(read().claude_model(), "mine");
    }

    #[test]
    fn every_layer_is_local_until_one_is_chosen() {
        for allowed in [true, false] {
            let models = resolve(&[], None, allowed).unwrap();
            assert_eq!(claude_of(&models), []);
            assert!(!models.use_claude_code(RuntimeKind::Pi));
        }
    }

    #[test]
    fn a_variable_wins_over_the_saved_choice() {
        let saved =
            r#"{ "chat": "claude", "permissions": "claude", "claude_model": "claude-saved" }"#;
        let models = resolve(&[], Some(saved), true).unwrap();
        assert_eq!(claude_of(&models), [Layer::Chat, Layer::Permissions]);
        assert_eq!(models.claude_model(), "claude-saved");

        let env = [
            ("EVY_CHAT_MODEL", "local"),
            ("EVY_STEERING_MODEL", "claude"),
            ("EVY_CLAUDE_MODEL", "claude-set"),
        ];
        let models = resolve(&env, Some(saved), true).unwrap();
        assert_eq!(claude_of(&models), [Layer::Permissions, Layer::Steering]);
        let set_by = Layer::ALL.map(|layer| models.choices()[&layer].set_by);
        let variables = [Some("EVY_CHAT_MODEL"), None, Some("EVY_STEERING_MODEL")];
        assert_eq!(set_by, variables);
        assert_eq!(models.claude_model(), "claude-set");
        assert!(models.use_claude_code(RuntimeKind::Hermes));

        let only_chat = resolve(&[("EVY_CHAT_MODEL", "claude")], None, true).unwrap();
        assert!(only_chat.is_claude(Layer::Chat));
        let agents = [RuntimeKind::Pi, RuntimeKind::Hermes];
        let through_claude_code = agents.map(|agent| only_chat.use_claude_code(agent));
        assert_eq!(through_claude_code, [true, false]);
    }

    #[test]
    fn a_choice_that_cannot_be_read_is_an_error_that_names_it() {
        let wrong = resolve(&[("EVY_PERMISSIONS_MODEL", "sonnet")], None, true).unwrap_err();
        assert!(wrong.contains("EVY_PERMISSIONS_MODEL"), "{wrong}");
        for saved in [r#"{ "chats": "claude" }"#, r#"{ "chat": "qwen" }"#, "{"] {
            let wrong = resolve(&[], Some(saved), true).unwrap_err();
            assert!(wrong.contains("models.json"), "{wrong}");
        }
    }

    #[test]
    fn a_release_build_refuses_claude() {
        let saved = r#"{ "steering": "claude" }"#;
        let refused = resolve(&[], Some(saved), false).unwrap_err();
        assert!(refused.contains("steering"), "{refused}");
        let env = [("EVY_STEERING_MODEL", "local")];
        assert!(resolve(&env, Some(saved), false).is_ok());
    }
}
