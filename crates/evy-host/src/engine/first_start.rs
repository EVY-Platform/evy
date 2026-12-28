//! The first start on a computer: one message says what EVY installs, from before it begins until EVY is
//! ready.
//!
//! It is the message of a [`Fix`] with every part that is not ready yet, so its progress, its Stop and what
//! becomes of it after a restart are those of any other fix. A part whose own start installs what is missing
//! only waits in it.

use evy_contracts::fill;
use evy_contracts::messages::FIRST_START;
use evy_contracts::model_failure::ModelFailure;
use evy_contracts::parts::{FixKind, PartHealth, PartId, PartStatus, REPAIR_TEXT};

use super::Core;
use super::fixes_held::installed_with;
use super::fixes_state::{By, End, Fix, How, Mend, State, Target, Tried};
use super::step_checker_state::library;
use crate::config::Component;
use crate::deps::manager::{Looked, ManagedTool};

impl Core {
    /// Begins that message, unless everything is there. Called once, before anything is installed.
    pub(super) async fn begin_first_start(&mut self) {
        let Some(manager) = (self.tools.manager.clone()).filter(|_| self.folder.is_new) else {
            return;
        };
        let parts = self.part_health().into_iter();
        let parts: Vec<PartStatus> = parts.filter(|p| p.health != PartHealth::Ready).collect();
        let needed: Vec<&str> = parts.iter().flat_map(|p| installed_with(p.id)).collect();
        let looked = match manager.observe_those(|tool| needed.contains(&tool)).await {
            Ok(looked) => looked,
            Err(e) => {
                // The look that every start makes next says so in the Tools panel too.
                let line = format!("looking for what is missing: {e:#}");
                return self.log.error(Component::Engine, line);
            }
        };
        let is_absent = |tool: &&ManagedTool| {
            let is =
                |of: &Looked| of.tool == tool.name && of.program.is_none() && of.failure.is_none();
            looked.iter().any(is)
        };
        let absent: Vec<&ManagedTool> = manager.tools().iter().filter(is_absent).collect();
        let labels = |part: PartId| -> Vec<String> {
            let its = installed_with(part);
            (absent.iter().filter(|tool| its.contains(&&*tool.name)))
                .map(|tool| tool.label.clone())
                .collect()
        };
        let mends: Vec<Mend> = (parts.into_iter())
            .map(|part| {
                let trouble = part.trouble().unwrap_or_default();
                // Without its server, no model is there either.
                let no_model = part.id == PartId::LocalModel
                    && part.waits_for == Some(PartId::Ollama)
                    && !labels(PartId::Ollama).is_empty();
                let mut mend = Mend::new(Target::Part(part.id), part.name, trouble);
                mend.absent = if no_model {
                    its_own_model()
                } else {
                    labels(part.id)
                };
                mend
            })
            .collect();
        if mends.iter().all(|mend| mend.absent.is_empty()) {
            return;
        }
        self.fixes.open.push(Fix {
            subject: FIRST_START.to_owned(),
            mends,
            kept: String::new(),
        });
    }

    /// The server is there and has no model: the message of a first start names that too.
    pub(super) fn note_absent_model(&mut self) {
        let failure = self.model_failure.borrow();
        if !matches!(&*failure, Some(ModelFailure::ModelMissing { .. })) {
            return;
        }
        let first = self.fixes.open.iter_mut().find(|fix| fix.is_first_start());
        let mut mends = first.into_iter().flat_map(|fix| &mut fix.mends);
        if let Some(model) = mends.find(|mend| mend.target == Target::Part(PartId::LocalModel)) {
            model.absent = its_own_model();
        }
    }

    /// What runs for `target` without a fix: its own start, which installs what it needs.
    pub(super) fn own_start_of(&self, target: &Target) -> Option<By> {
        if self.launch_of(target) {
            return Some(By::Launch);
        }
        let library = library().filter(|_| self.checker.awaits_library)?;
        let waits = *target == Target::Part(PartId::Classifier);
        waits.then(|| By::Tool(library.to_owned()))
    }

    /// Nothing is done for `mend` yet: what it needs comes first, or the install its own start asked for is
    /// still in the manager's queue.
    pub(super) fn is_in_line(&self, mend: &Mend, status: Option<&PartStatus>) -> bool {
        let waits = matches!(mend.state, State::Waiting | State::Judging { .. });
        let needs = status.is_some_and(|status| status.waits_for.is_some());
        let works = status.is_some_and(|status| status.step.is_some());
        let queued = || matches!(self.own_start_of(&mend.target), Some(By::Tool(_)));
        waits && !works && (needs || queued())
    }
}

fn its_own_model() -> Vec<String> {
    vec![REPAIR_TEXT.first_start.model.clone()]
}

impl Fix {
    pub(super) fn is_first_start(&self) -> bool {
        self.subject == FIRST_START
    }

    /// What EVY installs in a first start. `None`: nothing of that goes on.
    pub(super) fn installing(&self) -> Option<String> {
        let goes_on = |mend: &Mend| mend.goes_on() && !mend.absent.is_empty();
        if !self.mends.iter().any(goes_on) {
            return None;
        }
        let texts = &REPAIR_TEXT.first_start;
        let named = self.mends.iter().filter_map(|mend| {
            let Target::Part(part) = mend.target else {
                return None;
            };
            let told = !mend.goes_on() && !mend.end().is_some_and(End::works);
            (!told && !mend.absent.is_empty()).then(|| texts.purpose(part, &mend.absent))
        });
        let what = texts.what.of(&named.collect::<Vec<_>>());
        Some(fill(&texts.installing, &[("what", &what)]))
    }
}

impl Mend {
    /// It goes on as a first start does: it waits for its turn or its check, or is installed for the first
    /// time.
    pub(super) fn is_expected(&self) -> bool {
        let kind = match &self.state {
            State::Working(hand) => Some(hand.kind),
            State::Judging { kind, .. } | State::Stopping { kind, .. } => *kind,
            State::Waiting | State::Parked | State::Ended(_) => None,
        };
        let failed = |tried: &Tried| matches!(tried.how, How::Failed(_));
        !self.tried.iter().any(failed)
            && kind.is_none_or(|kind| kind == FixKind::Install && !self.absent.is_empty())
    }
}
