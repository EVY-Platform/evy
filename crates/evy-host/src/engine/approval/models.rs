//! The local models' jobs for the turn's checks, off the loop: reading what the owner asked for,
//! naming what a web page is about and scoring an operation. Each answer is kept with the turn or
//! the check that waits for it; [`Core::decide_if_ready`] then decides what waits for nothing
//! more.

use std::sync::Arc;

use super::unchecked::{CLASSIFIER, Unmade};
use super::{Classified, Intent, Naming, OpState, Score};
use crate::api::ClassifierStatus;
use crate::channel;
use crate::config::Component;
use crate::engine::facts::{self, PageQuery};
use crate::engine::health_state::Asker;
use crate::engine::intent::{Candidates, Failure, coverage};
use crate::engine::policy::table::PERMISSIONS;
use crate::engine::policy::{self, Operation};
use crate::engine::texts::TEXT;
use crate::engine::turn_state::AbortOnDrop;
use crate::engine::{ClassifierSource, Core, Projected, TaskMsg, classifier, hook_set};
use evy_contracts::fill;
use evy_contracts::parts::PartId;
use tokio::time::Instant;

impl Core {
    /// Keep what the owner wrote in the interactive turn, to read when its first native step
    /// arrives ([`begin_intent`](Self::begin_intent)).
    ///
    /// Every interactive turn that uses a native tool is read; scheduled turns never reach here.
    /// Extraction shares the agent's model, which answers one request at a time, so starting it
    /// with the turn would delay the agent's first reply by the whole extraction. A turn that
    /// uses no native tool needs no extraction at all.
    pub(in crate::engine) fn defer_intent(&mut self, text: String) {
        let turn = self
            .turn
            .as_mut()
            .expect("intent is kept for an admitted turn");
        turn.approvals.intent = Intent::Deferred(text);
    }

    /// A message joined the turn, so `text` is all I asked for in it now. The earlier reading no
    /// longer decides anything, whether it ended or not: steps wait for the new one, as they do at
    /// the start of a turn. What was spent stays spent.
    pub(in crate::engine) fn reread_intent(&mut self, text: String) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let approvals = &mut turn.approvals;
        approvals.extraction = None;
        let consumed = std::mem::take(&mut approvals.consumed);
        if let Intent::Ready { candidates, .. } = &approvals.intent {
            let spent = (consumed.iter()).filter_map(|at| candidates.requests.get(*at));
            approvals.spent.extend(spent.cloned());
        }
        let steps_wait = (approvals.ops.iter()).any(|op| matches!(op.state, OpState::Held));
        self.defer_intent(text);
        if steps_wait {
            self.begin_intent();
            self.decide_waiting();
        }
    }

    /// Start extracting what the owner asked for, off the loop, at the turn's first native step. Later
    /// steps find it started.
    ///
    /// The turn's steps wait until extraction answers or its timeout passes. A verified match
    /// may cover a requested step once and a matched prohibition denies it. A request that cannot be
    /// built stops the task ([`Core::refuse_unchecked`]); any other failure leaves ordinary policy in
    /// force. The call is cancelled when the turn is retired, and a result
    /// that arrives afterwards is ignored.
    pub(super) fn begin_intent(&mut self) {
        let conn_id = self.conn().map(|conn| conn.id());
        let timeout = self.config.settings.engine().intent.timeout;
        let extractor = self.approvals.intent.clone();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let Intent::Deferred(text) = &turn.approvals.intent else {
            return;
        };
        let text = text.clone();
        let generation = turn.generation;
        let message = move |result| TaskMsg::Intent {
            generation,
            conn_id,
            result,
        };
        let task = self.spawn_task(
            async move {
                let result =
                    match tokio::time::timeout(timeout, extractor.extract(text.clone())).await {
                        Ok(Ok(candidates)) => Ok((text, candidates)),
                        Ok(Err(failure)) => Err(failure),
                        Err(_) => Err(Failure::Timeout),
                    };
                message(result)
            },
            move |_| message(Err(Failure::Unreachable)),
        );
        let turn = self
            .turn
            .as_mut()
            .expect("intent starts with an admitted turn");
        turn.approvals.extraction = Some(AbortOnDrop(task));
        turn.approvals.intent = Intent::Pending;
    }

    pub(in crate::engine) fn on_intent(
        &mut self,
        generation: u64,
        conn_id: Option<u64>,
        result: Result<(String, Candidates), Failure>,
    ) {
        let log = self.log.clone();
        let Some(turn) = self.turn_of(generation, conn_id) else {
            return;
        };
        if turn.approvals.extraction.take().is_none() {
            return;
        }
        let checked = result.and_then(|(text, candidates)| match candidates.validate(&text) {
            Ok(()) => Ok((text, candidates)),
            Err(_) => Err(Failure::InvalidEvidence),
        });
        let mut recheck = false;
        turn.approvals.intent = match checked {
            Ok((text, candidates)) => {
                turn.approvals.consumed = coverage::spent_in(&candidates, &turn.approvals.spent);
                Intent::Ready { text, candidates }
            }
            Err(failure @ Failure::OversizedRequest) => {
                return self.refuse_unchecked(Unmade::Request, failure.into());
            }
            Err(reason) => {
                // Only the reason code: never the owner's text or the model's reply.
                log.info(
                    Component::Engine,
                    format!(
                        "could not read what was asked in this turn ({reason}); ordinary \
                         permission checks apply"
                    ),
                );
                recheck = reason.is_of_the_model();
                Intent::None
            }
        };
        if recheck {
            self.request_full_check(PartId::LocalModel, Asker::Health);
        }
        self.decide_waiting();
    }

    /// Decides every step that waits for nothing more.
    fn decide_waiting(&mut self) {
        self.start_naming();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let ids: Vec<String> = (turn.approvals.ops.iter())
            .map(|g| g.op.id().to_owned())
            .collect();
        for id in ids {
            self.decide_if_ready(&id);
        }
    }

    /// Ask the local model what each site a held browser step waits for is about, off the loop: once
    /// per site, and once more after a failure. Not while the owner's request is being read: both use
    /// the agent's model, which answers one call at a time, so a naming would spend its short timeout
    /// waiting.
    pub(super) fn start_naming(&mut self) {
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        if matches!(turn.approvals.intent, Intent::Pending) {
            return;
        }
        let wanted: Vec<(PageQuery, Instant)> = (turn.approvals.ops.iter())
            .filter_map(|entry| Some((entry.naming.clone()?, entry.deadline)))
            .collect();
        let timeout = self.config.settings.engine().page_subject.timeout;
        for (PageQuery { site, question }, deadline) in wanted {
            let attempt = match self.approvals.naming.get(&site) {
                None => 1,
                Some(Naming { failed: None, .. }) => continue,
                Some(Naming {
                    attempt,
                    failed: Some(failure),
                }) => {
                    if self.clock.now() + timeout > deadline {
                        return self.refuse_unchecked(Unmade::PageInTime, (*failure).into());
                    }
                    attempt + 1
                }
            };
            let naming = Naming {
                attempt,
                failed: None,
            };
            self.approvals.naming.insert(site.clone(), naming);
            let namer = self.approvals.page_namer.clone();
            let answer = move |result| TaskMsg::PageSubject {
                site,
                attempt,
                result,
            };
            let failed = answer.clone();
            self.spawn_task(
                async move {
                    let named = tokio::time::timeout(timeout, namer.name(question)).await;
                    answer(named.unwrap_or(Err(Failure::Timeout)))
                },
                move |_| failed(Err(Failure::Unreachable)),
            );
        }
    }

    /// The local model answered for `site`, asked for the `attempt`th time. A subject, the unknown one
    /// included, is kept for the life of the host process. After a failure it is asked once more, if a
    /// step still waits for it; a second one refuses the step. Only the reason code of a failure is
    /// logged, never the site, the address, the title or the reply.
    pub(in crate::engine) fn on_page_subject(
        &mut self,
        site: &str,
        attempt: u32,
        result: Result<String, Failure>,
    ) {
        let asked = self.approvals.naming.get(site);
        if asked.is_none_or(|naming| naming.attempt != attempt || naming.failed.is_some()) {
            return;
        }
        self.approvals.naming.remove(site);
        let result = result.and_then(|subject| {
            (PERMISSIONS.vocabulary.subjects().contains(&subject))
                .then_some(subject)
                .ok_or(Failure::InvalidReply)
        });
        let subject = match result {
            Ok(subject) => subject,
            Err(failure) => return self.page_not_named(site, attempt, failure),
        };
        (self.approvals.page_subjects).insert(site.to_owned(), subject.clone());
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let mut named = Vec::new();
        for entry in &mut turn.approvals.ops {
            if (entry.naming.as_ref()).is_none_or(|query| query.site != site) {
                continue;
            }
            entry.naming = None;
            let id = entry.op.id().to_owned();
            // The same id, turn and arguments: only the page's nature is new.
            if let Ok(op) = Operation::new(
                id.clone(),
                entry.op.context().clone(),
                facts::named(entry.op.facts(), &subject),
                entry.op.parameters().clone(),
            ) {
                entry.assessment = policy::assess(&op);
                entry.op = op;
            }
            named.push(id);
        }
        for id in named {
            self.decide_if_ready(&id);
        }
    }

    fn page_not_named(&mut self, site: &str, attempt: u32, failure: Failure) {
        self.log.info(
            Component::Engine,
            format!("could not tell what a web page is about ({failure})"),
        );
        let waits = self.turn.as_ref().is_some_and(|turn| {
            (turn.approvals.ops.iter())
                .filter_map(|entry| entry.naming.as_ref())
                .any(|query| query.site == site)
        });
        if !waits {
            return;
        }
        if attempt > 1 {
            return self.refuse_unchecked(Unmade::Page, failure.into());
        }
        let failed = Naming {
            attempt,
            failed: Some(failure),
        };
        self.approvals.naming.insert(site.to_owned(), failed);
        self.start_naming();
    }

    /// Load the classifier the engine was given, off the loop. Steps are held until it is ready, and
    /// refused if it fails (see [`classifier`]).
    pub(in crate::engine) fn start_classifier(&mut self, source: &ClassifierSource) {
        match source {
            #[cfg(feature = "test-support")]
            ClassifierSource::Ready(scorer) => {
                self.approvals.classifier = Some(Arc::clone(scorer));
                self.snap.classifier = ClassifierStatus::Ready;
            }
            #[cfg(feature = "test-support")]
            ClassifierSource::Starting(start) => {
                let start = start.clone();
                self.spawn_task(
                    async move {
                        let result = start.await.map(|scorer| (scorer, "scripted".to_owned()));
                        TaskMsg::ClassifierStarted { result }
                    },
                    |panic| TaskMsg::ClassifierStarted { result: Err(panic) },
                );
            }
            ClassifierSource::Packaged => {
                let settings = self.config.settings.classifier().clone();
                let library_dir = (self.config.classifier_library.clone())
                    .unwrap_or_else(|| settings.library_dir(&self.config.data_dir));
                self.snap.classifier = ClassifierStatus::Starting;
                self.spawn_task(
                    async move {
                        let loaded = tokio::task::spawn_blocking(move || {
                            classifier::start(&settings, &library_dir)
                        })
                        .await;
                        let result = match loaded {
                            Ok(Ok(classifier)) => {
                                let description = classifier.describe();
                                let scorer: Arc<dyn classifier::Score> = Arc::new(classifier);
                                Ok((scorer, description))
                            }
                            Ok(Err(e)) => Err(e.to_string()),
                            Err(e) => Err(format!("loading stopped: {e}")),
                        };
                        TaskMsg::ClassifierStarted { result }
                    },
                    |panic| TaskMsg::ClassifierStarted {
                        result: Err(format!("loading panicked: {panic}")),
                    },
                );
            }
        }
    }

    pub(in crate::engine) fn on_classifier_started(
        &mut self,
        result: Result<(Arc<dyn classifier::Score>, String), String>,
    ) {
        match result {
            Ok((scorer, description)) => {
                self.log.info(
                    Component::Engine,
                    format!("the local permission model is ready: {description}"),
                );
                self.approvals.classifier = Some(scorer);
                self.snap.classifier = ClassifierStatus::Ready;
            }
            Err(reason) => self.classifier_failed(reason),
        }
        let held: Vec<String> = self.turn.as_ref().map_or_default(|turn| {
            (turn.approvals.ops.iter())
                .map(|entry| entry.op.id().to_owned())
                .collect()
        });
        for id in held {
            self.start_scoring(&id, 1);
        }
    }

    fn classifier_failed(&mut self, reason: String) {
        self.log.warn(
            Component::Engine,
            format!("the local permission model failed, so no step can run: {reason}"),
        );
        self.approvals.classifier = None;
        self.snap.classifier = ClassifierStatus::Failed(reason);
    }

    /// `op`'s facts as the classifier takes them, or `None` when the contract has no words for them.
    pub(super) fn classifier_inputs(&self, op: &Operation, tool: &str) -> Option<Vec<String>> {
        let inputs = match classifier::projection::project(op.facts()) {
            Ok(inputs) if !hook_set(&self.hooks.no_classifier_inputs) => inputs,
            ended => {
                let why = ended.err().map_or_default(|e| format!(": {e:#}"));
                self.log.warn(
                    Component::Engine,
                    format!(
                        "operation {} has no inputs for the local permission model{why}",
                        op.id()
                    ),
                );
                return None;
            }
        };
        if let Some(projected) = &self.hooks.projected {
            channel::tell(
                projected,
                Projected {
                    operation: op.id().to_owned(),
                    tool: tool.to_owned(),
                },
            );
        }
        Some(inputs)
    }

    /// Have the classifier score the held step `id`, off the loop, for the `attempt`th time. While
    /// the classifier starts the step waits; if it failed the step is refused.
    pub(super) fn start_scoring(&mut self, id: &str, attempt: u32) {
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        // A step refused with the others is gone, and is not refused again.
        let Some(entry) = turn.approvals.op(id) else {
            return;
        };
        let scorer = match &self.snap.classifier {
            ClassifierStatus::Starting => return,
            ClassifierStatus::Ready => self.approvals.classifier.clone(),
            ClassifierStatus::Failed(_) => None,
        };
        let Some(scorer) = scorer else {
            return self.refuse_unchecked(Unmade::AnyScore, CLASSIFIER);
        };
        let generation = turn.generation;
        let inputs = entry.inputs.clone();
        let timeout = self.config.settings.classifier().timeout;
        let operation = id.to_owned();
        let answer = move |result| {
            TaskMsg::Classified(Classified {
                generation,
                operation,
                attempt,
                result,
            })
        };
        let failed = answer.clone();
        let task = self.spawn_task(
            async move {
                answer(
                    match tokio::time::timeout(timeout, scorer.score(inputs)).await {
                        Ok(result) => result,
                        Err(_) => Err(String::from("no answer in time")),
                    },
                )
            },
            move |panic| failed(Err(format!("scoring panicked: {panic}"))),
        );
        if let Some(entry) = (self.turn.as_mut()).and_then(|turn| turn.approvals.op_mut(id)) {
            entry.score = Score::Asked {
                attempt,
                _scoring: AbortOnDrop(task),
            };
        }
    }

    /// The classifier answered. An answer for another turn or an earlier attempt, or for an operation
    /// already decided, is dropped. A failure is asked once more, if that can end before the step's
    /// deadline. A second one means the classifier does not work, and no step runs without it.
    pub(in crate::engine) fn on_classified(&mut self, answer: Classified) {
        let Classified {
            generation,
            operation: id,
            attempt,
            result,
        } = answer;
        let retry_ends = self.clock.now() + self.config.settings.classifier().timeout;
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if turn.generation != generation {
            return;
        }
        let Some(entry) = turn.approvals.op_mut(&id) else {
            return;
        };
        if !matches!(entry.score, Score::Asked { attempt: asked, .. } if asked == attempt) {
            return;
        }
        let reason = match result {
            Ok(prediction) => {
                entry.score = Score::Known(prediction);
                return self.decide_if_ready(&id);
            }
            Err(reason) => reason,
        };
        let in_time = retry_ends <= entry.deadline;
        self.log.info(
            Component::Engine,
            format!("no answer from the local permission model for operation {id} ({reason})"),
        );
        if attempt > 1 {
            self.classifier_failed(fill(&TEXT.unchecked.failed_twice, &[("reason", &reason)]));
            self.refuse_unchecked(Unmade::Score, CLASSIFIER);
        } else if in_time {
            self.start_scoring(&id, attempt + 1);
        } else {
            self.refuse_unchecked(Unmade::ScoreInTime, CLASSIFIER);
        }
    }
}
