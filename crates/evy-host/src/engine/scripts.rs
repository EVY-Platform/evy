//! Answers from a test's script in place of the local models (see `EngineParts::with_*_script`).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use evy_contracts::parts::SubCheck;
use evy_contracts::wire_name;
use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared};

use super::checks::{CheckFault, Checked, PartChecks};
use super::classifier::{Score, verified};
use super::intent::steer::{SteerAbout, SteerQuestion, SteerReader, SteerReading};
use super::intent::{Candidates, Failure, IntentExtractor, PageNamer, PageQuestion};
use super::parts::{LocalClients, MakeClients};
use super::policy::Prediction;
use super::{ClassifierSource, EngineParts};
use crate::config::defaults::ClassifierSettings;
use crate::config::{HostConfig, Settings};
use crate::deps::manager::ToolManager;
pub use crate::tools::google::scripts::ScriptedGoogle;

/// Owner text in, the intent extractor's JSON out (`None`: the extraction fails; the word
/// `oversized_request`: its request cannot be built).
pub type IntentScript = Arc<dyn Fn(&str) -> BoxFuture<'static, Option<String>> + Send + Sync>;

/// An operation's projected classifier inputs in, a prediction's JSON out (`None`: scoring
/// fails).
pub type ClassifierScript =
    Arc<dyn Fn(Vec<String>) -> BoxFuture<'static, Option<String>> + Send + Sync>;

/// What a classifier that starts answers with, or why it did not start.
pub type ClassifierStart = BoxFuture<'static, Result<ClassifierScript, String>>;

/// A [`ClassifierStart`] as the engine takes it.
pub(super) type ScriptedStart = Shared<BoxFuture<'static, Result<Arc<dyn Score>, String>>>;

/// A page's address and title in, a subject word out (`None`: the naming fails).
pub type PageScript =
    Arc<dyn Fn(&str, Option<&str>) -> BoxFuture<'static, Option<String>> + Send + Sync>;

/// The message that started the task and the new message in, a word of `config/contracts/steer.json`
/// out (`None`: the reading fails).
pub type SteerScript = Arc<dyn Fn(&str, &str) -> BoxFuture<'static, Option<String>> + Send + Sync>;

/// The settings of a model in, what it answers out: asked each time EVY calls another model.
#[derive(Clone)]
pub struct ModelScripts(pub Arc<dyn Fn(&Settings) -> Scripts + Send + Sync>);

/// What one model answers.
pub type Scripts = (IntentScript, PageScript, SteerScript);

impl std::fmt::Debug for ModelScripts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelScripts").finish_non_exhaustive()
    }
}

/// The configuration of a host in, its tools out.
pub type HostTools = Arc<dyn Fn(&HostConfig) -> anyhow::Result<ToolManager> + Send + Sync>;

/// What makes the tools for each pair I choose.
#[derive(Clone)]
pub struct ToolScript(pub HostTools);

impl std::fmt::Debug for ToolScript {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolScript").finish_non_exhaustive()
    }
}

impl ModelScripts {
    pub(super) fn clients(&self) -> MakeClients {
        let scripts = self.0.clone();
        Arc::new(move |settings| {
            let (intent, pages, steer) = scripts(settings);
            LocalClients {
                intent: Arc::new(Scripted(intent)),
                pages: Arc::new(ScriptedPages(pages)),
                steer: Arc::new(steer),
            }
        })
    }
}

impl EngineParts {
    /// Every check of a part passes, for tests.
    #[must_use]
    pub fn with_working_parts(mut self) -> Self {
        self.checks = Arc::new(Working);
        self
    }

    /// Answer the classifier from a script instead of the native models, for tests: an
    /// operation's projected inputs in, the prediction's JSON out (`None`: scoring fails).
    #[must_use]
    pub fn with_classifier_script(mut self, script: ClassifierScript) -> Self {
        self.classifier = ClassifierSource::Ready(Arc::new(ScriptedClassifier(script)));
        self
    }

    /// Start the classifier as `start` says, off the loop, for tests: until it resolves the
    /// classifier is starting.
    #[must_use]
    pub fn with_classifier_start(mut self, start: ClassifierStart) -> Self {
        let started = start.map(|script| -> Result<Arc<dyn Score>, String> {
            Ok(Arc::new(ScriptedClassifier(script?)))
        });
        self.classifier = ClassifierSource::Starting(started.boxed().shared());
        self
    }

    /// A classifier that does not start, for the reason `why`, for tests.
    #[must_use]
    pub fn with_classifier_start_failure(self, why: &str) -> Self {
        self.with_classifier_start(std::future::ready(Err(why.to_owned())).boxed())
    }

    /// Answer what each web page is about from a script instead of a model, for tests: the
    /// page's address (without query or fragment) and title in, a subject word out (`None`: the
    /// naming fails).
    #[must_use]
    pub fn with_page_script(mut self, script: PageScript) -> Self {
        self.pages = Arc::new(ScriptedPages(script));
        self
    }

    /// Answer intent extraction from a script instead of a model, for tests: the owner's text
    /// in, the extractor's JSON out (`None`: extraction fails).
    #[must_use]
    pub fn with_intent_script(mut self, script: IntentScript) -> Self {
        self.intent = Arc::new(Scripted(script));
        self
    }

    /// Answer whether a message sent during a task is about it from a script instead of a model,
    /// for tests.
    #[must_use]
    pub fn with_steer_script(mut self, script: SteerScript) -> Self {
        self.steer = Arc::new(script);
        self
    }
}

/// A local model that does not answer.
pub(crate) struct Unanswered;

#[async_trait]
impl IntentExtractor for Unanswered {
    async fn extract(&self, _message: String) -> Result<Candidates, Failure> {
        Err(Failure::Unreachable)
    }
}

#[async_trait]
impl PageNamer for Unanswered {
    async fn name(&self, _page: PageQuestion) -> Result<String, Failure> {
        Err(Failure::Unreachable)
    }
}

#[async_trait]
impl SteerReader for Unanswered {
    async fn read(&self, _question: SteerQuestion) -> SteerReading {
        Err(Failure::Unreachable).into()
    }
}

/// See [`EngineParts::with_working_parts`].
struct Working;

#[async_trait]
impl PartChecks for Working {
    async fn look(&self, _of: &Checked) -> Result<Vec<SubCheck>, CheckFault> {
        Ok(Vec::new())
    }

    async fn check(&self, _of: &Checked) -> Result<(), CheckFault> {
        Ok(())
    }

    async fn models(&self, _address: &str) -> Result<Vec<String>, CheckFault> {
        Ok(Vec::new())
    }
}

/// An extractor answering from a script, for tests (see `EngineParts::with_intent_script`).
struct Scripted(IntentScript);

#[async_trait]
impl IntentExtractor for Scripted {
    async fn extract(&self, message: String) -> Result<Candidates, Failure> {
        let json = (self.0)(&message).await.ok_or(Failure::Unreachable)?;
        let unsent = Failure::OversizedRequest;
        if json == wire_name(&unsent) {
            return Err(unsent);
        }
        Candidates::parse(&json).map_err(|_invalid| Failure::InvalidReply)
    }
}

/// A page namer answering from a script, for tests (see `EngineParts::with_page_script`).
struct ScriptedPages(PageScript);

#[async_trait]
impl PageNamer for ScriptedPages {
    async fn name(&self, page: PageQuestion) -> Result<String, Failure> {
        (self.0)(&page.address, page.title.as_deref())
            .await
            .ok_or(Failure::Unreachable)
    }
}

/// A steer reader answering from a script, for tests (see `EngineParts::with_steer_script`).
#[async_trait]
impl SteerReader for SteerScript {
    async fn read(&self, question: SteerQuestion) -> SteerReading {
        let word = self(&question.task, &question.message).await;
        word.ok_or(Failure::Unreachable)
            .and_then(|word| {
                (SteerAbout::ALL.into_iter())
                    .find(|about| about.as_str() == word)
                    .ok_or(Failure::InvalidReply)
            })
            .into()
    }
}

/// A classifier answering from a script, for tests (see
/// `EngineParts::with_classifier_script`).
struct ScriptedClassifier(ClassifierScript);

#[async_trait]
impl Score for ScriptedClassifier {
    async fn score(&self, vector: Vec<String>) -> Result<Prediction, String> {
        let verified = verified(&vector);
        let json = (self.0)(vector)
            .await
            .ok_or_else(|| String::from("the script gave no answer"))?;
        let prediction: Prediction =
            serde_json::from_str(&json).map_err(|e| format!("the script's answer: {e}"))?;
        // Like the native models: whether the facts were verified comes from the inputs.
        Ok(Prediction {
            verified,
            ..prediction
        })
    }

    /// Nothing has to be started for it.
    fn limit(&self, settings: &ClassifierSettings) -> Duration {
        settings.timeout
    }
}
