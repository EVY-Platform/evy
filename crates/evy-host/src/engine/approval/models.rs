//! The local models' jobs for the turn's checks, off the loop: reading what the owner asked for,
//! naming what a web page is about and scoring an operation. Each answer is kept with the turn or
//! the check that waits for it; [`Core::decide_if_ready`] then decides what waits for nothing
//! more.

use std::sync::Arc;

use super::{Intent, OpState};
use crate::api::ClassifierStatus;
use crate::channel;
use crate::config::Component;
use crate::engine::facts::{self, PageQuery};
use crate::engine::intent::{Candidates, Failure, coverage};
use crate::engine::policy::table::PERMISSIONS;
use crate::engine::policy::{self, Operation};
use crate::engine::turn_state::AbortOnDrop;
use crate::engine::{ClassifierSource, Core, Projected, TaskMsg, classifier};
use evy_contracts::wire_name;

impl Core {
    /// Keep what the owner wrote in the interactive turn, to read when its first native step
    /// arrives ([`begin_intent`](Self::begin_intent)).
    ///
    /// Every interactive turn that uses a native tool is read; scheduled turns never reach here.
    /// Extraction shares the agent's model, which answers one request at a time, so starting it
    /// with the turn would delay the agent's first reply by the whole extraction. A turn that
    /// uses no native tool needs no extraction at all.
    pub(in crate::engine) fn defer_intent(&mut self, text: String) {
        let settings = &self.config.settings.engine().intent;
        let intent = if text.len() > settings.limits.max_request_bytes {
            self.log.info(
                Component::Engine,
                "this request is too long to read; ordinary permission checks apply",
            );
            Intent::None
        } else {
            Intent::Deferred(text)
        };
        let turn = self
            .turn
            .as_mut()
            .expect("intent is kept for an admitted turn");
        turn.approvals.intent = intent;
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

    /// Start extracting what the owner asked for, off the loop, at the turn's first native step.
    ///
    /// The turn's steps wait until extraction answers or its timeout passes. A verified match
    /// may cover a requested step once and a matched prohibition denies it; any failure leaves
    /// ordinary policy in force. The call is cancelled when the turn is retired, and a result
    /// that arrives afterwards is ignored.
    pub(super) fn begin_intent(&mut self) {
        let conn_id = self.conn().map(|conn| conn.id());
        let timeout = self.config.settings.engine().intent.timeout;
        let extractor = self.approvals.intent.clone();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let Intent::Deferred(text) = std::mem::take(&mut turn.approvals.intent) else {
            return;
        };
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
                        Ok(Err(failure)) => Err(wire_name(&failure)),
                        Err(_) => Err(wire_name(&Failure::Timeout)),
                    };
                message(result)
            },
            move |_| message(Err(wire_name(&Failure::Unreachable))),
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
        result: Result<(String, Candidates), String>,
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
            Err(_) => Err(wire_name(&Failure::InvalidEvidence)),
        });
        turn.approvals.intent = match checked {
            Ok((text, candidates)) => {
                turn.approvals.consumed = coverage::spent_in(&candidates, &turn.approvals.spent);
                Intent::Ready { text, candidates }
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
                Intent::None
            }
        };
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

    /// Ask the local model what each site a held browser step waits for is about, once per
    /// site, off the loop. Not while the owner's request is being read: both use the agent's
    /// model, which answers one call at a time, so a naming would spend its short timeout
    /// waiting.
    pub(super) fn start_naming(&mut self) {
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        if matches!(turn.approvals.intent, Intent::Pending) {
            return;
        }
        let wanted: Vec<PageQuery> = (turn.approvals.ops.iter())
            .filter_map(|entry| entry.naming.clone())
            .collect();
        let timeout = self.config.settings.engine().page_subject.timeout;
        for PageQuery { site, question } in wanted {
            if !self.approvals.naming.insert(site.clone()) {
                continue;
            }
            let namer = self.approvals.page_namer.clone();
            let answered = site.clone();
            self.spawn_task(
                async move {
                    let result = match tokio::time::timeout(timeout, namer.name(question)).await {
                        Ok(Ok(subject)) => Ok(subject),
                        Ok(Err(failure)) => Err(wire_name(&failure)),
                        Err(_) => Err(wire_name(&Failure::Timeout)),
                    };
                    TaskMsg::PageSubject {
                        site: answered,
                        result,
                    }
                },
                move |_| TaskMsg::PageSubject {
                    site,
                    result: Err(wire_name(&Failure::Unreachable)),
                },
            );
        }
    }

    /// The local model answered for `site`: a subject is kept for the life of the host process;
    /// a failure is not, and the steps that waited go ahead with their page not established.
    /// Only the reason code of a failure is logged, never the site, the address, the title or
    /// the reply.
    pub(in crate::engine) fn on_page_subject(
        &mut self,
        site: &str,
        result: Result<String, String>,
    ) {
        self.approvals.naming.remove(site);
        let result = result.and_then(|subject| {
            (PERMISSIONS.vocabulary.subjects().contains(&subject))
                .then_some(subject)
                .ok_or_else(|| wire_name(&Failure::InvalidReply))
        });
        let subject = match result {
            Ok(subject) => {
                self.approvals
                    .page_subjects
                    .insert(site.to_owned(), subject.clone());
                subject
            }
            Err(reason) => {
                self.log.info(
                    Component::Engine,
                    format!(
                        "could not tell what a web page is about ({reason}); the step goes \
                         ahead and is recorded as not established"
                    ),
                );
                PERMISSIONS.vocabulary.unknown_category.clone()
            }
        };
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

    /// Load the classifier the engine was given, off the loop. Until it is ready, and for good
    /// if it fails, steps are decided by the decision table alone (see [`classifier`]).
    pub(in crate::engine) fn start_classifier(&mut self, source: ClassifierSource) {
        match source {
            ClassifierSource::Absent => {
                self.snap.classifier =
                    ClassifierStatus::Unavailable(String::from("this host was started without it"));
            }
            #[cfg(feature = "test-support")]
            ClassifierSource::Ready(scorer) => {
                self.approvals.classifier = Some(scorer);
                self.snap.classifier = ClassifierStatus::Ready;
            }
            #[cfg(feature = "test-support")]
            ClassifierSource::Starting(start) => {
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
            Err(reason) => {
                self.log.warn(
                    Component::Engine,
                    format!(
                        "the local permission model is unavailable, so the decision table alone \
                         decides: {reason}"
                    ),
                );
                self.snap.classifier = ClassifierStatus::Unavailable(reason);
            }
        }
    }

    /// Score `op`'s projected inputs off the loop, if the classifier is ready. The operation
    /// waits for the answer, the classifier's timeout or the end of its turn.
    pub(super) fn start_scoring(
        &mut self,
        op: &Operation,
        tool: &str,
        generation: u64,
    ) -> Option<AbortOnDrop> {
        // Contract words only: never a path, an address, a page's subject or the owner's words.
        let vector = match classifier::projection::project(op.facts()) {
            Ok(vector) => vector,
            Err(e) => {
                self.log.warn(
                    Component::Engine,
                    format!(
                        "operation {} has no inputs for the local permission model, so the \
                         decision table alone decides: {e:#}",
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
        let scorer = self.approvals.classifier.clone()?;
        let timeout = self.config.settings.classifier().timeout;
        let operation = op.id().to_owned();
        let failed = operation.clone();
        let task = self.spawn_task(
            async move {
                let result = match tokio::time::timeout(timeout, scorer.score(vector)).await {
                    Ok(result) => result,
                    Err(_) => Err(String::from("no answer in time")),
                };
                TaskMsg::Classified {
                    generation,
                    operation,
                    result,
                }
            },
            move |panic| TaskMsg::Classified {
                generation,
                operation: failed,
                result: Err(format!("scoring panicked: {panic}")),
            },
        );
        Some(AbortOnDrop(task))
    }

    /// The classifier answered for operation `id` of turn `generation`. An answer for another
    /// turn, for an operation already decided or after its timeout is dropped. A failure leaves
    /// the table's answer.
    pub(in crate::engine) fn on_classified(
        &mut self,
        generation: u64,
        id: &str,
        result: Result<policy::Prediction, String>,
    ) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if turn.generation != generation {
            return;
        }
        let Some(entry) = turn.approvals.op_mut(id) else {
            return;
        };
        if entry.scoring.take().is_none() || !matches!(entry.state, OpState::Held) {
            return;
        }
        match result {
            Ok(prediction) => entry.prediction = Some(prediction),
            Err(reason) => self.log.info(
                Component::Engine,
                format!(
                    "no answer from the local permission model for operation {id} ({reason}), \
                     so the decision table alone decides"
                ),
            ),
        }
        self.decide_if_ready(id);
    }
}
