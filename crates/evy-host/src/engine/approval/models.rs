//! The local models' jobs for the turn's checks, off the loop: reading what the owner asked for,
//! naming what a web page is about and scoring an operation. Each answer is kept with the turn or
//! the check that waits for it; [`Core::decide_if_ready`] then decides what waits for nothing
//! more.

use std::sync::Arc;

use super::reading::{Intent, Reading};
use super::unchecked::{CLASSIFIER, Cause, Unmade};
use super::{Approvals, Classified, Naming, OpState, Score};
use crate::api::ClassifierStatus;
use crate::channel;
use crate::config::Component;
use crate::config::claude::Layer;
use crate::engine::facts::{self, PageQuery};
use crate::engine::health_state::Asker;
use crate::engine::intent::{Failure, coverage};
use crate::engine::policy::table::PERMISSIONS;
use crate::engine::policy::{self, Operation};
use crate::engine::recover_state::step_words;
use crate::engine::texts::TEXT;
use crate::engine::turn_state::AbortOnDrop;
use crate::engine::{ClassifierSource, Core, Projected, TaskMsg, classifier, hook_set};
use evy_contracts::fill;
use tokio::time::Instant;

impl Approvals {
    /// When the first of the steps not decided yet runs out of time. `None`: no step waits.
    fn held_until(&self) -> Option<Instant> {
        (self.ops.iter())
            .filter(|entry| matches!(entry.state, OpState::Held))
            .map(|entry| entry.deadline)
            .min()
    }

    /// What the reading covered is spent, whatever is read next.
    fn keep_spent(&mut self) {
        let consumed = std::mem::take(&mut self.consumed);
        if let Intent::Ready { candidates, .. } = &self.intent {
            let spent = (consumed.iter()).filter_map(|at| candidates.requests.get(*at));
            self.spent.extend(spent.cloned());
        }
    }

    /// The state the turn goes on with after a pause: no question, answer or reading from before it,
    /// and what was spent stays spent.
    pub(in crate::engine) fn after_pause(mut self) -> Approvals {
        self.keep_spent();
        Approvals {
            spent: self.spent,
            ..Approvals::default()
        }
    }

    /// The step `id` that waits for an answer: its tool and what it does.
    pub(in crate::engine) fn step(&self, id: &str) -> Option<(&str, &Operation)> {
        self.op(id).map(|entry| (entry.tool.as_str(), &entry.op))
    }

    /// The steps that wait for an answer, in the words I would be asked with.
    pub(in crate::engine) fn waiting_steps(&self) -> Vec<String> {
        (self.ops.iter())
            .map(|entry| step_words(&entry.tool, &entry.shown))
            .collect()
    }
}

impl Core {
    /// Keep what the owner wrote in the interactive turn, to read when its first native step
    /// arrives ([`begin_intent`](Self::begin_intent)).
    ///
    /// Every interactive turn that uses a native tool is read; scheduled turns never reach here.
    /// Extraction shares the agent's model, unless I chose another for it, and that model answers one
    /// request at a time. Starting it with the turn would delay the agent's first reply by the whole
    /// extraction. A turn that uses no native tool needs no extraction at all.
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
        approvals.keep_spent();
        let steps_wait = approvals.held_until().is_some();
        self.defer_intent(text);
        if steps_wait {
            self.begin_intent();
            self.decide_waiting();
        }
    }

    /// Start extracting what the owner asked for at the turn's first native step. Later steps find it
    /// started.
    pub(super) fn begin_intent(&mut self) {
        if let Some(turn) = self.turn.as_ref()
            && let Intent::Deferred(text) = &turn.approvals.intent
        {
            self.start_reading(text.clone(), 1);
        }
    }

    /// Extract what the owner asked for in `text`, off the loop, for the `attempt`th time.
    ///
    /// The turn's steps wait until extraction answers or its timeout passes. A verified match may
    /// cover a requested step once and a matched prohibition denies it.
    fn start_reading(&mut self, text: String, attempt: u32) {
        let conn_id = self.conn().map(|conn| conn.id());
        let timeout = self.config.settings.engine().intent.timeout;
        let extractor = self.approvals.intent.clone();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        turn.approvals.readings += 1;
        let number = turn.approvals.readings;
        let generation = turn.generation;
        let answer = move |result| {
            TaskMsg::Intent(Reading {
                generation,
                conn_id,
                number,
                result,
            })
        };
        let asked = text.clone();
        let task = self.spawn_task(
            async move {
                let read = tokio::time::timeout(timeout, extractor.extract(asked)).await;
                answer(read.unwrap_or(Err(Failure::Timeout)))
            },
            move |_| answer(Err(Failure::Unreachable)),
        );
        if let Some(turn) = self.turn.as_mut() {
            turn.approvals.intent = Intent::Pending {
                text,
                attempt,
                number,
                _extraction: AbortOnDrop(task),
            };
        }
    }

    /// The local model answered what the owner asked for. An answer for another turn or an earlier
    /// reading is dropped. After a failure the message is read once more, if that can end before the
    /// deadline of every step that waits; otherwise no step runs unread ([`Core::refuse_unchecked`]). A
    /// request that cannot be built, or whose model is not on this computer, would fail again, so it is
    /// not tried again.
    pub(in crate::engine) fn on_intent(&mut self, answer: Reading) {
        let retry_ends = self.clock.now() + self.config.settings.engine().intent.timeout;
        let Some(turn) = self.turn_of(answer.generation, answer.conn_id) else {
            return;
        };
        let approvals = &mut turn.approvals;
        let Some((text, attempt)) = approvals.intent.answered(answer.number) else {
            return;
        };
        let checked = answer.result.and_then(|candidates| {
            (candidates.validate(&text))
                .map(|()| candidates)
                .map_err(|_invalid| Failure::InvalidEvidence)
        });
        let failure = match checked {
            Ok(candidates) => {
                approvals.consumed = coverage::spent_in(&candidates, &approvals.spent);
                approvals.intent = Intent::Ready { text, candidates };
                return self.decide_waiting();
            }
            Err(failure) => failure,
        };
        let held_until = approvals.held_until();
        // Only the reason code: never the owner's text or the model's reply.
        self.log.info(
            Component::Engine,
            format!("could not read what was asked in this turn ({failure})"),
        );
        if failure.is_of_the_model() {
            self.request_full_check(self.part_of(Layer::Requests), Asker::Health);
        }
        // With no step left waiting, the next one has the message read.
        let Some(deadline) = held_until else {
            return;
        };
        let unsent = matches!(failure, Failure::OversizedRequest | Failure::NotLoopback);
        if attempt > 1 || unsent || retry_ends > deadline {
            let cause = Cause::of(failure, self.part_of(Layer::Requests));
            return self.refuse_unchecked(Unmade::Request, cause);
        }
        self.start_reading(text, attempt + 1);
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
    /// the agent's model, unless I chose another for one of them, and that model answers one call at a
    /// time, so a naming would spend its short timeout waiting.
    pub(super) fn start_naming(&mut self) {
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        if matches!(turn.approvals.intent, Intent::Pending { .. }) {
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
                    ..
                }) => {
                    if self.clock.now() + timeout > deadline {
                        let cause = Cause::of(*failure, self.part_of(Layer::Pages));
                        return self.refuse_unchecked(Unmade::PageInTime, cause);
                    }
                    attempt + 1
                }
            };
            let number = self.next_op();
            let naming = Naming {
                attempt,
                number,
                failed: None,
            };
            self.approvals.naming.insert(site.clone(), naming);
            let namer = self.approvals.page_namer.clone();
            let answer = move |result| TaskMsg::PageSubject {
                site,
                number,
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

    /// The local model answered the question `number`, about `site`. An answer to another question
    /// than the one that waits is dropped. A subject, the unknown one
    /// included, is kept for the life of the host process. After a failure it is asked once more, if a
    /// step still waits for it; a second one refuses the step. Only the reason code of a failure is
    /// logged, never the site, the address, the title or the reply.
    pub(in crate::engine) fn on_page_subject(
        &mut self,
        site: &str,
        number: u64,
        result: Result<String, Failure>,
    ) {
        let asked = self.approvals.naming.get(site);
        let Some(attempt) = asked
            .filter(|naming| naming.number == number && naming.failed.is_none())
            .map(|naming| naming.attempt)
        else {
            return;
        };
        self.approvals.naming.remove(site);
        let result = result.and_then(|subject| {
            (PERMISSIONS.vocabulary.subjects().contains(&subject))
                .then_some(subject)
                .ok_or(Failure::InvalidReply)
        });
        let subject = match result {
            Ok(subject) => subject,
            Err(failure) => return self.page_not_named(site, number, attempt, failure),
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

    fn page_not_named(&mut self, site: &str, number: u64, attempt: u32, failure: Failure) {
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
            let cause = Cause::of(failure, self.part_of(Layer::Pages));
            return self.refuse_unchecked(Unmade::Page, cause);
        }
        let failed = Naming {
            attempt,
            number,
            failed: Some(failure),
        };
        self.approvals.naming.insert(site.to_owned(), failed);
        self.start_naming();
    }

    /// Load the classifier the engine was given, off the loop. No task starts before it is ready
    /// ([`Core::blocked`]).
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
            Err(reason) => self.classifier_failed(&reason),
        }
    }

    /// It stays failed until EVY starts again, so the reason ends with that.
    fn classifier_failed(&mut self, reason: &str) {
        self.log.warn(
            Component::Engine,
            format!("the local permission model failed, so no step can run: {reason}"),
        );
        self.approvals.classifier = None;
        let values = [("reason", reason.trim_end_matches('.'))];
        let why = fill(&TEXT.unchecked.no_checker, &values);
        self.snap.classifier = ClassifierStatus::Failed(why);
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

    /// Have the classifier score the held step `id`, off the loop, for the `attempt`th time. It is
    /// there: a step that arrives without it is refused, and its failure pauses the task.
    pub(super) fn start_scoring(&mut self, id: &str, attempt: u32) {
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        // A step refused with the others is gone, and is not refused again.
        let Some(entry) = turn.approvals.op(id) else {
            return;
        };
        let scorer = (self.approvals.classifier.clone())
            .expect("a step is held only while the classifier works");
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
            self.classifier_failed(&fill(&TEXT.unchecked.failed_twice, &[("reason", &reason)]));
            self.pause_for_parts();
        } else if in_time {
            self.start_scoring(&id, attempt + 1);
        } else {
            self.refuse_unchecked(Unmade::ScoreInTime, CLASSIFIER);
        }
    }
}
