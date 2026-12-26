//! What the engine keeps of the classifier to start it with, and the fixes that bring it back.
//! [`super::step_checker`] starts it.

use std::sync::Arc;

use async_trait::async_trait;
use evy_contracts::parts::{FixKind, PartId};
use tokio::sync::watch;

use super::classifier::Score;
use super::classifier::program::{Cure, Seat, Unready};
use super::fixes_state::{Applies, FixFailed, FixHandler, FixWork};
use super::parts::ClassifierSource;
use crate::deps::progress::ProgressSink;
use crate::deps::{self, Purpose};

/// What the engine keeps to start the classifier with.
pub(super) struct StepChecker {
    pub(super) source: ClassifierSource,
    pub(super) seat: Seat,
    /// Its library is being installed, and it starts after that.
    pub(super) awaits_library: bool,
    /// What can help, since it last failed.
    pub(super) cure: watch::Sender<Cure>,
}

impl StepChecker {
    pub(super) fn new(source: ClassifierSource) -> StepChecker {
        StepChecker {
            source,
            seat: Seat::default(),
            awaits_library: false,
            cure: watch::Sender::new(Cure::StartAgain),
        }
    }

    /// The fixes of the classifier.
    pub(super) fn fixes(&self) -> Vec<(PartId, FixKind, FixHandler)> {
        let start = FixHandler::Work(Arc::new(StartAgain(self.cure.subscribe())));
        let download = library().map(|tool| FixHandler::Tool(tool.to_owned()));
        let kinds = [
            (FixKind::StartAgain, Some(start)),
            (FixKind::DownloadAgain, download),
        ];
        (kinds.into_iter())
            .filter_map(|(kind, handler)| Some((PartId::Classifier, kind, handler?)))
            .collect()
    }
}

/// The tool that is the classifier's library.
pub(super) fn library() -> Option<&'static str> {
    deps::registry().ok()?.chosen(Purpose::StepChecker)
}

/// The full check after each fix starts the program: the one that failed is over by then.
#[derive(Debug)]
struct StartAgain(watch::Receiver<Cure>);

#[async_trait]
impl FixWork for StartAgain {
    fn applies(&self) -> Applies {
        match &*self.0.borrow() {
            Cure::Update(why) => Applies::TellMe(why.clone()),
            Cure::StartAgain | Cure::Library => Applies::Yes,
        }
    }

    async fn run(&self, _progress: ProgressSink) -> Result<(), FixFailed> {
        Ok(())
    }
}

/// A classifier that answers, with a line for the log.
pub(super) type Started = Result<(Arc<dyn Score>, String), Unready>;
