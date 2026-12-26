//! The fixes of the model server and of EVY's model. What each does is with the model manager
//! ([`ModelRepairs`]); which one can help follows from why the last check failed.

use std::sync::Arc;

use async_trait::async_trait;
use evy_contracts::fill;
use evy_contracts::model_failure::ModelFailure;
use evy_contracts::parts::{FixKind, PartId, REPAIR_TEXT};
use tokio::sync::watch;

use super::fixes_state::{Applies, FixFailed, FixHandler, FixWork};
use crate::config::ModelSettings;
use crate::config::endpoints::OllamaManagement;
use crate::deps::manager::FailedChange;
use crate::deps::progress::ProgressSink;
use crate::model::{ModelManager, ModelRepairs, Program};

/// Why EVY's model does not work, as its manager or its last check says. `None`: neither does.
pub(super) type Failure = watch::Sender<Option<ModelFailure>>;

/// The fixes of the server and the model of `manager`, which follow the failure that is sent there.
pub(super) fn open(
    manager: &Arc<dyn ModelManager>,
    settings: &ModelSettings,
) -> (Failure, Vec<(PartId, FixKind, FixHandler)>) {
    let failure = Failure::new(None);
    let fixes = fixes(manager, &failure, settings);
    (failure, fixes)
}

/// [`open`], for a failure that is followed already.
pub(super) fn fixes(
    manager: &Arc<dyn ModelManager>,
    failure: &Failure,
    settings: &ModelSettings,
) -> Vec<(PartId, FixKind, FixHandler)> {
    let is_here = settings.ollama().management() == OllamaManagement::Local;
    let model = |kind, does| {
        let failure = failure.subscribe();
        let work: Arc<dyn FixWork> = Arc::new(ModelFix {
            kind,
            failure,
            does,
        });
        (PartId::LocalModel, kind, FixHandler::Work(work))
    };
    if !is_here {
        return vec![model(FixKind::Install, Does::Nothing)];
    }
    let Some(repairs) = manager.clone().repairs() else {
        return Vec::new();
    };
    let server = |kind| {
        let repairs = repairs.clone();
        let work: Arc<dyn FixWork> = Arc::new(ServerFix { kind, repairs });
        (PartId::Ollama, kind, FixHandler::Work(work))
    };
    vec![
        server(FixKind::Install),
        server(FixKind::StartAgain),
        model(FixKind::Install, Does::Download(repairs.clone())),
        model(FixKind::DownloadAgain, Does::Download(repairs.clone())),
    ]
}

impl From<FailedChange> for FixFailed {
    fn from(failed: FailedChange) -> FixFailed {
        FixFailed {
            reason: format!("{:#}", failed.error),
            held: failed.held,
        }
    }
}

/// Installs the server, or starts the one that is there.
#[derive(Debug)]
struct ServerFix {
    kind: FixKind,
    repairs: Arc<dyn ModelRepairs>,
}

#[async_trait]
impl FixWork for ServerFix {
    fn applies(&self) -> Applies {
        let texts = &REPAIR_TEXT.fix.record;
        let installs = self.kind == FixKind::Install;
        match self.repairs.program() {
            Program::Unusable(why) => Applies::TellMe(why),
            Program::Found if installs => Applies::Skip(texts.installed.clone()),
            Program::Missing if !installs => Applies::Skip(texts.not_installed.clone()),
            Program::Found | Program::Missing => Applies::Yes,
        }
    }

    async fn run(&self, progress: ProgressSink) -> Result<(), FixFailed> {
        let done = if self.kind == FixKind::Install {
            self.repairs.install_server(&progress).await
        } else {
            self.repairs.start_server(&progress).await
        };
        Ok(done?)
    }
}

#[derive(Debug)]
enum Does {
    Download(Arc<dyn ModelRepairs>),
    /// The model is on another computer, where EVY changes nothing.
    Nothing,
}

/// Downloads a model that is missing, or what is EVY's own of one that is there and does not work.
#[derive(Debug)]
struct ModelFix {
    kind: FixKind,
    failure: watch::Receiver<Option<ModelFailure>>,
    does: Does,
}

#[async_trait]
impl FixWork for ModelFix {
    fn applies(&self) -> Applies {
        let texts = &REPAIR_TEXT.fix;
        let failure = self.failure.borrow();
        if let Does::Nothing = self.does {
            let reason = failure.as_ref().map_or_default(ModelFailure::text);
            return Applies::TellMe(fill(&texts.elsewhere, &[("reason", &reason)]));
        }
        if let Some(why) = failure.as_ref().and_then(ModelFailure::beyond_repair) {
            return Applies::TellMe(why);
        }
        let installs = self.kind == FixKind::Install;
        match &*failure {
            Some(ModelFailure::ServerUnreachable { .. }) => {
                Applies::Skip(texts.record.needs.clone())
            }
            Some(ModelFailure::ModelMissing { .. }) if installs => Applies::Yes,
            Some(ModelFailure::ModelMissing { .. }) => {
                Applies::Skip(texts.record.not_installed.clone())
            }
            _ if installs => Applies::Skip(texts.record.installed.clone()),
            _ => Applies::Yes,
        }
    }

    async fn run(&self, progress: ProgressSink) -> Result<(), FixFailed> {
        match &self.does {
            Does::Download(repairs) => Ok(repairs.download(&progress).await?),
            Does::Nothing => Ok(()),
        }
    }
}
