//! How the engine starts the classifier, the part that scores each step, and what brings it back.
//!
//! It is started with EVY, after its library is installed when there is none, and again as the check of
//! each fix ([`Core::prove`]). Until it is ready, no step runs.

use std::sync::Arc;

use async_trait::async_trait;
use evy_contracts::parts::{FixKind, PartId, REPAIR_TEXT};
use tokio::sync::watch;
use tokio::time::timeout;

use super::classifier::{Classifier, Cure, Score, Seat, Unready, golden_vector};
use super::fixes_state::{Applies, FixFailed, FixHandler, FixWork};
use super::{ClassifierSource, Core, TaskMsg};
use crate::api::ClassifierStatus;
use crate::config::Component;
use crate::deps::manager::FailedChange;
use crate::deps::progress::ProgressSink;
use crate::deps::{self, Purpose};

/// What the engine keeps to start the classifier with.
pub(super) struct StepChecker {
    source: ClassifierSource,
    seat: Seat,
    /// Its library is being installed, and it starts after that.
    awaits_library: bool,
    /// What can help, since it last failed.
    cure: watch::Sender<Cure>,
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
fn library() -> Option<&'static str> {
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

impl Core {
    /// Starts the classifier with EVY. A computer that never had its library gets it first.
    pub(super) fn start_checker(&mut self) {
        #[cfg(feature = "test-support")]
        if let ClassifierSource::Ready(scorer) = &self.checker.source {
            self.approvals.classifier = Some(Arc::clone(scorer));
            self.snap.classifier = ClassifierStatus::Ready;
            return;
        }
        self.snap.classifier = ClassifierStatus::Starting;
        let missing = matches!(self.checker.source, ClassifierSource::Packaged)
            && !Classifier::has_library(&self.config);
        if missing && library().is_some_and(|tool| self.tools.ask_for_fix(tool)) {
            self.checker.awaits_library = true;
        } else {
            self.load_checker(false);
        }
    }

    /// Starts the classifier again, unless it works or is starting.
    pub(super) fn restart_checker(&mut self) {
        if matches!(self.snap.classifier, ClassifierStatus::Failed(_)) {
            self.snap.classifier = ClassifierStatus::Starting;
            self.load_checker(true);
        }
    }

    /// `proves`: it is ready only once it also scored a golden vector the way a step is scored.
    fn load_checker(&mut self, proves: bool) {
        let settings = self.config.settings.classifier().clone();
        let start = self.start_of_checker();
        let work = async move {
            let (scorer, description) = start.await?;
            if proves {
                let vector = golden_vector()?;
                (timeout(scorer.limit(&settings), scorer.score(vector)).await)
                    .unwrap_or_else(|_| Err("no answer in time".to_owned()))
                    .map_err(Unready::now)?;
            }
            Ok((scorer, description))
        };
        self.spawn_task(
            async move { TaskMsg::ClassifierStarted { result: work.await } },
            |panic| TaskMsg::ClassifierStarted {
                result: Err(Unready::now(format!("loading panicked: {panic}"))),
            },
        );
    }

    fn start_of_checker(&self) -> futures::future::BoxFuture<'static, Started> {
        match &self.checker.source {
            #[cfg(feature = "test-support")]
            ClassifierSource::Ready(scorer) => {
                let scorer = Arc::clone(scorer);
                Box::pin(async move { Ok((scorer, "scripted".to_owned())) })
            }
            #[cfg(feature = "test-support")]
            ClassifierSource::Starting(start) => {
                let start = start.clone();
                Box::pin(async move {
                    let scorer = start.await.map_err(Unready::now)?;
                    Ok((scorer, "scripted".to_owned()))
                })
            }
            ClassifierSource::Packaged => {
                let (config, seat) = (self.config.clone(), self.checker.seat.clone());
                Box::pin(async move {
                    let classifier = Classifier::packaged(&config, seat).await?;
                    let description = classifier.describe();
                    let scorer: Arc<dyn Score> = Arc::new(classifier);
                    Ok((scorer, description))
                })
            }
        }
    }

    pub(super) fn on_checker_started(&mut self, result: Started) {
        match result {
            Ok((scorer, description)) => {
                self.log.info(
                    Component::Engine,
                    format!("the local permission model is ready: {description}"),
                );
                self.approvals.classifier = Some(scorer);
                self.snap.classifier = ClassifierStatus::Ready;
            }
            Err(unready) => self.checker_failed(unready),
        }
    }

    /// No step runs until a fix brings it back.
    pub(super) fn checker_failed(&mut self, Unready { reason, cure }: Unready) {
        self.log.warn(
            Component::Engine,
            format!("the local permission model failed, so no step can run: {reason}"),
        );
        self.approvals.classifier = None;
        self.checker.cure.send_replace(cure);
        self.snap.classifier = ClassifierStatus::Failed(reason);
    }

    /// The manager installed `tool`, or did not: the classifier that waited for it starts.
    pub(super) fn on_checker_installed(&mut self, tool: &str, result: Result<(), &FailedChange>) {
        if library() != Some(tool) {
            return;
        }
        match result {
            Ok(()) if std::mem::take(&mut self.checker.awaits_library) => self.load_checker(false),
            Ok(()) => {}
            Err(failed) => self.no_library(format!("{:#}", failed.error)),
        }
    }

    /// The library the classifier waits for, if it does, is not installed for `reason`.
    pub(super) fn no_library(&mut self, reason: String) {
        if std::mem::take(&mut self.checker.awaits_library) {
            self.checker_failed(Unready {
                reason,
                cure: Cure::Library,
            });
        }
    }

    /// What the install the classifier waits for does now.
    pub(super) fn checker_step(&self) -> Option<&str> {
        let running = (self.tools.running()).filter(|_| self.checker.awaits_library)?;
        let tool = &self.tools.all()[running.fixes()?].name;
        (library() == Some(tool)).then_some(&*running.step)
    }

    /// Whether another copy of `tool` can help. One of the classifier's library cannot when that is whole.
    pub(super) fn may_be_at_fault(&self, tool: &str) -> Result<(), String> {
        if library() == Some(tool) && *self.checker.cure.borrow() != Cure::Library {
            return Err(REPAIR_TEXT.fix.record.fits.clone());
        }
        Ok(())
    }
}
