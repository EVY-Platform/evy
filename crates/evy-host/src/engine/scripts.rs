//! Answers from a test's script in place of the local models (see `EngineParts::with_*_script`).

use std::sync::Arc;

use async_trait::async_trait;

use super::classifier::{Score, verified};
use super::intent::{Candidates, Failure, IntentExtractor, PageNamer, PageQuestion};
use super::policy::Prediction;

/// Owner text in, the intent extractor's JSON out (`None`: the extraction fails).
pub type IntentScript =
    Arc<dyn Fn(&str) -> futures::future::BoxFuture<'static, Option<String>> + Send + Sync>;

/// An operation's projected classifier inputs in, a prediction's JSON out (`None`: scoring
/// fails).
pub type ClassifierScript =
    Arc<dyn Fn(Vec<String>) -> futures::future::BoxFuture<'static, Option<String>> + Send + Sync>;

/// A page's address and title in, a subject word out (`None`: the naming fails).
pub type PageScript = Arc<
    dyn Fn(&str, Option<&str>) -> futures::future::BoxFuture<'static, Option<String>> + Send + Sync,
>;

/// An extractor answering from a script, for tests (see `EngineParts::with_intent_script`).
pub(super) struct Scripted(pub IntentScript);

#[async_trait]
impl IntentExtractor for Scripted {
    async fn extract(&self, message: String) -> Result<Candidates, Failure> {
        let json = (self.0)(&message).await.ok_or(Failure::Unreachable)?;
        Candidates::parse(&json).map_err(|_invalid| Failure::InvalidReply)
    }
}

/// A page namer answering from a script, for tests (see `EngineParts::with_page_script`).
pub(super) struct ScriptedPages(pub PageScript);

#[async_trait]
impl PageNamer for ScriptedPages {
    async fn name(&self, page: PageQuestion) -> Result<String, Failure> {
        (self.0)(&page.address, page.title.as_deref())
            .await
            .ok_or(Failure::Unreachable)
    }
}

/// A classifier answering from a script, for tests (see
/// `EngineParts::with_classifier_script`).
pub(super) struct ScriptedClassifier(pub ClassifierScript);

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
}
