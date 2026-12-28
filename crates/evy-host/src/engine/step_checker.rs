//! How the engine starts the classifier, the part that scores each step, and what it does after a
//! failure ([`StepChecker`]).
//!
//! It is started with EVY, after its library is installed when there is none, and again as the check of
//! each fix ([`Core::prove`]). Until it is ready, no step runs.
//!
//! [`StepChecker`]: super::step_checker_state::StepChecker

use std::sync::Arc;

use evy_contracts::parts::REPAIR_TEXT;
use tokio::time::timeout;

use super::classifier::Score;
use super::classifier::program::{Classifier, Cure, Unready, golden_vector};
use super::fixes_state::Applies;
use super::step_checker_state::{Started, library};
use super::{ClassifierSource, Core, TaskMsg};
use crate::api::ClassifierStatus;
use crate::config::Component;
use crate::deps::installs::MESSAGES;
use crate::deps::manager::FailedChange;

impl Core {
    /// Starts the classifier with EVY. A computer that never had its library gets it first,
    /// unless I stopped that: it then fails, and its message has the button that goes on.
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
        let holds = self.folder.local.holds();
        let stopped = |tool: &str| holds.iter().any(|hold| hold.tool == tool);
        let install = library().filter(|tool| missing && !stopped(tool));
        if install.is_some_and(|tool| self.tools.ask_for_fix(tool)) {
            self.checker.awaits_library = true;
        } else {
            self.load_checker();
        }
    }

    /// Starts the classifier again, unless it works or is starting.
    pub(super) fn restart_checker(&mut self) {
        if matches!(self.snap.classifier, ClassifierStatus::Failed(_)) {
            self.snap.classifier = ClassifierStatus::Starting;
            self.load_checker();
        }
    }

    /// It is ready only once it also scored a golden vector the way a step is scored.
    fn load_checker(&mut self) {
        let settings = self.config.settings.classifier().clone();
        let start = self.start_of_checker();
        let work = async move {
            let (scorer, description) = start.await?;
            let vector = golden_vector()?;
            (timeout(scorer.limit(&settings), scorer.score(vector)).await)
                .unwrap_or_else(|_| Err("no answer in time".to_owned()))
                .map_err(Unready::now)?;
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
            Ok(()) if std::mem::take(&mut self.checker.awaits_library) => self.load_checker(),
            Ok(()) => {}
            Err(failed) => self.no_library(format!("{:#}", failed.error)),
        }
    }

    /// The install of `tool` was stopped before it began.
    pub(super) fn withdrew(&mut self, tool: &str) {
        if library() == Some(tool) {
            self.no_library(MESSAGES.by_me.clone());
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

    /// Whether another copy of `tool` can help. One of the classifier's library cannot when that is whole:
    /// the manager would install nothing.
    pub(super) fn another_copy_of(&self, tool: &str) -> Applies {
        if library() != Some(tool) {
            return Applies::Yes;
        }
        match &*self.checker.cure.borrow() {
            Cure::Library => Applies::Yes,
            Cure::StartAgain => Applies::Skip(REPAIR_TEXT.fix.record.fits.clone()),
            Cure::Update(why) => Applies::TellMe(why.clone()),
        }
    }
}
