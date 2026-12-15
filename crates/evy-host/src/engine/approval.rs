//! The approval state: every native tool call of the active turn is decided before it runs, and
//! the owner answers the questions that needs from the desktop.
//!
//! - **Gate calls.** A runtime's gate sends `prepare` before a tool runs. The engine turns the
//!   call into policy facts ([`super::facts`]), builds one immutable [`Operation`] with a
//!   host-issued id (a retry of the same tool call with the same arguments keeps it), assesses
//!   it, has the local classifier score it off the loop (the call waits for the answer, the
//!   classifier's timeout or the end of the turn) and joins the two answers
//!   ([`policy::join`]), matches it against what the owner asked for in this turn (each match
//!   is consumed once), looks up saved grants and decides. Proceed records the operation as pending with the
//!   authority each check relies on and answers with a one-time permit; deny and pause are
//!   recorded and answered at once; a question holds the gate's call until the owner answers,
//!   the question expires, the gate hangs up, or the turn is stopped, switched or shut down.
//!   `claim` spends the permit against the final arguments (any change is refused) and
//!   `complete` records what happened, even after the turn ended.
//! - **Questions.** One question per check, access before action. Approve counts once for this
//!   operation; Remember (offered only when the decision table allows remembering) stages a
//!   grant and saves the batch only after every check is approved, the operation is recorded
//!   and the gate claims its permit. This call uses one-time prompt authority. Decline denies.
//!   A command is decided like any other call, by what it touches: it never asks for being a
//!   command. One whose text establishes nothing proceeds (Phase 1 does not isolate the shell),
//!   and the audit records that with the `unestablished_resource` reason; a scheduled turn runs
//!   none. Questions are display data ([`ApprovalView`]); the
//!   reply handles stay here. At most the configured number wait at once: one more stops the
//!   turn and denies everything still waiting, granting nothing.
//! - **Native challenges.** ACP and the gate have no shared, verified effect identity.
//!   Each native request needs its own decision. Approval selects only the allow-once option.
//! - **Lifetime.** All of this belongs to the turn. Stop, expiry, overflow, a switch's drain
//!   (questions stay answerable until the turn ends) and shutdown retire it: waiting gates are
//!   denied, permits not yet claimed are cancelled in the store, native requests are answered
//!   `cancelled`, in-flight intent extraction and scoring are cancelled, and a reply that still
//!   ends normally afterwards is not committed. An accepted Stop wins over that late normal end
//!   even when nothing was waiting. Expiry and overflow end the turn with a message in its
//!   chat, scheduled turns included.
//! - **Privacy.** Arguments, previews, recipients and amounts are never logged or serialized;
//!   `Debug` shows ids and states only.

use std::collections::{BTreeSet, VecDeque};

use async_trait::async_trait;
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::Core;
use super::facts::{self, Derived, PageQuery, Pages, Shown, Subjects, TOOL_FACTS};
use super::grants::{GrantId, NewGrant, PermissionStore};
use super::intent::ollama::Failure;
use super::intent::{Candidates, IntentExtractor, OwnerInput, PageNamer, PageQuestion, Selection};
use super::operations::{
    AuditReason, Authority, Code, Event as Audit, Outcome as Observed, Refusal, Source, Verdict,
};
use super::policy::{
    self, Basis, Check, CheckSource, Coverage, Decision, Kind, Operation, Reason, Recurrence,
    Ruling, TaskSource, TurnContext,
};
use super::turn::TurnPhase;
use crate::acp::{PermissionOptionKind, PermissionReply, PermissionRequest, RequestKey};
use crate::api::{ApprovalKey, ApprovalView, Event, OwnerDecision, PromptSelection};
use crate::config::Component;
use crate::contracts::{PAGE_SUBJECT, PERMISSIONS, wire_name};
use crate::record::{new_id, now_ms};
use crate::runtime::RuntimeKind;
use crate::tools::permissions::{
    ClaimReply, ClaimRequest, CompleteRequest, ExecutorRequest, Outcome, PreflightRequest,
    PrepareReply,
};

// ---------------------------------------------------------------------------------------------
// Owner-facing text
// ---------------------------------------------------------------------------------------------

mod view;
use view::TEXT;

// ---------------------------------------------------------------------------------------------
// Turn-local state
// ---------------------------------------------------------------------------------------------

/// What the owner asked for in this turn, as far as extraction got.
#[derive(Default)]
pub(super) enum Intent {
    /// Nothing was extracted: a scheduled turn, an input too large, or extraction failed or ran
    /// out of time. Ordinary policy decides every step.
    #[default]
    None,
    /// An interactive turn whose first native step has not arrived yet. Extraction starts with
    /// that step, when the model is no longer busy with the agent's first reply.
    Deferred(OwnerInput),
    /// Extraction runs; gate calls wait for it.
    Pending,
    Ready {
        input: OwnerInput,
        candidates: Candidates,
    },
}

/// Cancel the model call when the turn is retired, including on early exits.
struct IntentExtraction(tokio::task::AbortHandle);

impl Drop for IntentExtraction {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Cancel scoring when the operation's turn is retired, including on early exits.
struct Scoring(tokio::task::AbortHandle);

impl Drop for Scoring {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The approval state of the active turn.
#[derive(Default)]
pub(super) struct Approvals {
    ops: Vec<GateOp>,
    /// Unresolved questions, oldest first.
    questions: Vec<Question>,
    pub intent: Intent,
    /// Opt-in extraction still running. Dropped on retirement, which cancels it.
    extraction: Option<IntentExtraction>,
    /// Indices of extracted requests already spent on an operation.
    consumed: BTreeSet<usize>,
    /// A question or native request was cancelled, expired or overflowed: a reply that still
    /// ends normally is not committed.
    pub interrupted: bool,
    /// Why the approval state stopped the turn (shown in the chat in place of "Stopped.").
    pub end_error: Option<String>,
}

impl std::fmt::Debug for Approvals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Approvals")
            .field("operations", &self.ops.len())
            .field("questions", &self.questions.len())
            .field("interrupted", &self.interrupted)
            .finish_non_exhaustive()
    }
}

impl Approvals {
    /// The questions the snapshot shows, oldest first.
    pub(super) fn views(&self) -> Vec<ApprovalView> {
        self.questions.iter().map(|q| q.view.clone()).collect()
    }

    /// The earliest question deadline.
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.questions.iter().map(|q| q.deadline).min()
    }

    /// Reply handles of gate calls still waiting, to notice a gate that hangs up.
    pub(super) fn waiting_replies(&mut self) -> Vec<&mut oneshot::Sender<PrepareReply>> {
        (self.ops.iter_mut())
            .filter_map(|op| match &mut op.state {
                OpState::Held { reply } | OpState::Asking { reply, .. } => Some(reply),
                _ => None,
            })
            .collect()
    }

    fn op(&self, id: &str) -> Option<&GateOp> {
        self.ops.iter().find(|op| op.op.id() == id)
    }

    fn op_mut(&mut self, id: &str) -> Option<&mut GateOp> {
        self.ops.iter_mut().find(|op| op.op.id() == id)
    }
}

/// One gate call of this turn. Its facts live in `op`.
struct GateOp {
    op: Operation,
    /// Set while a browser step waits for its site's subject.
    naming: Option<Naming>,
    staged: Vec<NewGrant>,
    tool: String,
    tool_call_id: String,
    /// The decision table's labels.
    assessment: policy::Assessment,
    /// Set while the local classifier scores this operation. Dropped on retirement, which
    /// cancels it.
    scoring: Option<Scoring>,
    /// What the local classifier said, once it answered in time.
    prediction: Option<policy::Prediction>,
    shown: Shown,
    /// Latest answer time, shared by extraction and every sequential question.
    deadline: Instant,
    expires_at_ms: i64,
    state: OpState,
}

impl GateOp {
    /// Still waiting for its site's subject or for the classifier.
    fn waits(&self) -> bool {
        self.naming.is_some() || self.scoring.is_some()
    }
}

/// What a browser step's facts are derived from again once its site's subject is known. The
/// page's address and title stay here, in memory only.
struct Naming {
    query: PageQuery,
    request: PreflightRequest,
    workspace: String,
    pages: Pages,
}

enum OpState {
    /// Waiting for intent extraction, or for the page's subject, before deciding.
    Held {
        reply: oneshot::Sender<PrepareReply>,
    },
    /// Waiting for the owner.
    Asking {
        reply: oneshot::Sender<PrepareReply>,
        /// Checks still to answer, the one asked first.
        pending: VecDeque<Check>,
        authority: Vec<(Kind, Authority)>,
    },
    Permitted {
        permit: String,
        expires: Instant,
        /// Not recorded in the store (it was unavailable and nothing protected was involved).
        memory_only: bool,
    },
    Claimed,
    /// Denied, paused or cancelled: the answer a retry of the same call gets.
    Closed {
        reply: PrepareReply,
    },
}

/// What a question decides.
enum Asks {
    /// One check of one gate operation.
    Check { op: String, check: Check },
    /// An independent ACP request. Its option IDs never confer gate authority.
    Native {
        key: RequestKey,
        allow: Option<String>,
        refusal: PermissionReply,
    },
}

struct Question {
    view: ApprovalView,
    deadline: Instant,
    asks: Asks,
}

/// The narrowest option that allows: allow once. A request offering only broader ones gets
/// none.
fn allow_once(request: &PermissionRequest) -> Option<String> {
    (request.options.iter())
        .find(|o| o.kind == PermissionOptionKind::AllowOnce)
        .map(|o| o.id.clone())
}

/// Refuse once where offered, else answer `cancelled` (which grants nothing either).
fn refusal(request: &PermissionRequest) -> PermissionReply {
    (request.options.iter())
        .find(|o| o.kind == PermissionOptionKind::RejectOnce)
        .map_or(PermissionReply::Cancelled, |o| {
            PermissionReply::Selected(o.id.clone())
        })
}

/// A trusted selection from the desktop, in the extractor's terms. A selection whose terms do
/// not parse is dropped whole.
pub(super) fn selection(selected: PromptSelection) -> Option<Selection> {
    let terms = match selected.terms {
        None => None,
        Some(terms) => Some(policy::Terms {
            amount: policy::Amount::parse(&terms.amount)?,
            currency: terms.currency.trim().to_ascii_uppercase(),
            recurrence: serde_json::from_value::<Recurrence>(serde_json::Value::String(
                terms.recurrence,
            ))
            .ok()?,
        }),
    };
    Some(Selection {
        label: selected.label,
        domain: selected.domain,
        document: selected.document,
        account: selected.account,
        terms,
    })
}

// ---------------------------------------------------------------------------------------------
// The engine's side
// ---------------------------------------------------------------------------------------------

/// How a gate operation ends without running.
enum Refuse {
    Deny(String),
    Pause(String),
}

impl Refuse {
    fn reply(self) -> PrepareReply {
        match self {
            Refuse::Deny(reason) => PrepareReply::Deny { reason },
            Refuse::Pause(reason) => PrepareReply::Pause { reason },
        }
    }
}

/// An extractor answering from a script, for tests (see `EngineParts::with_intent_script`).
pub(super) struct Scripted(pub super::IntentScript);

#[async_trait]
impl IntentExtractor for Scripted {
    async fn extract(&self, input: OwnerInput) -> anyhow::Result<Candidates> {
        let json = (self.0)(&input.text).await.ok_or(Failure::Unreachable)?;
        Ok(Candidates::parse(&json).map_err(|_| Failure::InvalidReply)?)
    }
}

/// A page namer answering from a script, for tests (see `EngineParts::with_page_script`).
pub(super) struct ScriptedPages(pub super::PageScript);

#[async_trait]
impl PageNamer for ScriptedPages {
    async fn name(&self, page: PageQuestion) -> anyhow::Result<String> {
        Ok((self.0)(&page.address, page.title.as_deref())
            .await
            .ok_or(Failure::Unreachable)?)
    }
}

/// A classifier answering from a script, for tests (see
/// `EngineParts::with_classifier_script`).
pub(super) struct ScriptedClassifier(pub super::ClassifierScript);

#[async_trait]
impl super::classifier::Score for ScriptedClassifier {
    async fn score(&self, vector: Vec<String>) -> Result<policy::Prediction, String> {
        let verified = super::classifier::verified(&vector);
        let json = (self.0)(vector)
            .await
            .ok_or_else(|| String::from("the script gave no answer"))?;
        let prediction: policy::Prediction =
            serde_json::from_str(&json).map_err(|e| format!("the script's answer: {e}"))?;
        // Like the native models: whether the facts were verified comes from the inputs.
        Ok(policy::Prediction {
            verified,
            ..prediction
        })
    }
}

/// The reason code of an extraction error: all that is logged about it.
fn failure_code(error: &anyhow::Error) -> String {
    wire_name(
        error
            .downcast_ref::<Failure>()
            .unwrap_or(&Failure::InvalidReply),
    )
}

/// Recover before publishing the store to the engine or its history reader.
/// On failure ordinary work continues and protected steps pause.
pub(super) fn open_permissions(
    config: &crate::config::HostConfig,
    log: &crate::api::LogSink,
) -> Option<PermissionStore> {
    let settings = &config.settings.engine().permissions;
    let store = PermissionStore::open(&config.layout(), settings)
        .inspect_err(|e| {
            log.error(
                Component::Engine,
                format!("opening permissions failed, protected steps pause: {e}"),
            )
        })
        .ok()?;
    let recovered = store
        .recover(now_ms())
        .inspect_err(|e| {
            log.error(
                Component::Engine,
                format!("recovering permissions failed, protected steps pause: {e}"),
            )
        })
        .ok()?;
    if recovered.expired != 0 || recovered.unknown != 0 {
        log.info(
            Component::Engine,
            format!(
                "recovered permissions: {} expired, {} unknown",
                recovered.expired, recovered.unknown
            ),
        );
    }
    Some(store)
}

impl Core {
    fn owner(&self) -> String {
        TOOL_FACTS.owner.clone()
    }

    fn approval_timeout(&self) -> std::time::Duration {
        self.config.settings.engine().approvals.timeout
    }

    fn store(&self) -> Option<&PermissionStore> {
        self.permissions.as_ref()
    }

    /// Record an audit event; a failure is logged and changes nothing already decided.
    fn audit(&self, op: &Operation, event: Audit) {
        if let Some(store) = self.store()
            && let Err(e) = store.record_decision(op, &event, now_ms())
        {
            self.log.warn(
                Component::Engine,
                format!("recording a permission decision for {}: {e}", op.id()),
            );
        }
    }

    /// The owner's saved grants in plain words, for the snapshot.
    pub(super) fn refresh_grants(&mut self) -> bool {
        let owner = self.owner();
        let views = self
            .store()
            .map(|store| store.views(&owner, &self.host_id, now_ms()));
        match views {
            Some(Ok(views)) => self.snap.grants = views,
            Some(Err(e)) => {
                self.log.warn(Component::Engine, format!("{e}"));
                return false;
            }
            None => self.snap.grants.clear(),
        }
        true
    }

    // -----------------------------------------------------------------------------------------
    // Gate calls
    // -----------------------------------------------------------------------------------------

    pub(super) fn on_permission(&mut self, request: ExecutorRequest) {
        match request {
            ExecutorRequest::Prepare {
                runtime,
                generation,
                request,
                reply,
                deadline,
            } => self.on_prepare(runtime, generation, request, reply, deadline),
            ExecutorRequest::Claim {
                runtime,
                generation,
                request,
                reply,
            } => {
                if reply.is_closed() {
                    return;
                }
                let id = request.operation.clone();
                let answer = self.on_claim(runtime, generation, request);
                let claimed = matches!(answer, ClaimReply::Claimed { .. });
                if reply.send(answer).is_ok()
                    && claimed
                    && let Some(gate) = self.turn.as_mut().and_then(|t| t.approvals.op_mut(&id))
                {
                    let staged = std::mem::take(&mut gate.staged);
                    self.save_staged(&staged);
                }
            }
            ExecutorRequest::Complete { request, reply, .. } => {
                if self.on_complete(request) {
                    let _ = reply.send(());
                }
            }
        }
    }

    /// The turn context a call from `runtime` in `generation` for `session` belongs to, if
    /// that is the live turn.
    fn live_context(
        &self,
        runtime: RuntimeKind,
        generation: u64,
        session: &str,
    ) -> Option<TurnContext> {
        let turn = self.turn.as_ref()?;
        let TurnPhase::Streaming { session_id, .. } = &turn.phase else {
            return None;
        };
        let connection = self.running()?.conn.id();
        let live = turn.generation == generation
            && turn.runtime == runtime
            && session_id == session
            && !turn.cancelling
            && self.closing.is_none();
        live.then(|| TurnContext {
            owner: self.owner(),
            host: self.host_id.clone(),
            runtime,
            connection,
            session: session_id.clone(),
            generation,
            source: if turn.scheduled.is_some() {
                TaskSource::Scheduled
            } else {
                TaskSource::Interactive
            },
        })
    }

    fn on_prepare(
        &mut self,
        runtime: RuntimeKind,
        generation: u64,
        request: PreflightRequest,
        reply: oneshot::Sender<PrepareReply>,
        deadline: Instant,
    ) {
        let deadline = deadline - self.config.settings.engine().approvals.reply_margin;
        let reasons = &TOOL_FACTS.reasons;
        if reply.is_closed() {
            return;
        }
        if deadline <= Instant::now() {
            let _ = reply.send(PrepareReply::Deny {
                reason: reasons.expired.clone(),
            });
            return;
        }
        let Some(context) = self.live_context(runtime, generation, &request.session_id) else {
            let _ = reply.send(PrepareReply::Deny {
                reason: reasons.no_active_turn.clone(),
            });
            return;
        };
        let workspace = self.adapter(runtime).describe().session_cwd;
        let no_pages = facts::Pages::default();
        let pages = (self.pages.get(&(runtime, context.connection))).unwrap_or(&no_pages);
        let Derived {
            facts,
            shown,
            query,
        } = facts::derive(runtime, &request, &workspace, pages, &self.page_subjects);
        let naming = query.map(|query| Naming {
            query,
            request: request.clone(),
            workspace: workspace.clone(),
            pages: pages.clone(),
        });
        let op = match Operation::new(new_id(), context, facts, request.arguments) {
            Ok(op) => op,
            Err(e) => {
                self.log.warn(
                    Component::Engine,
                    format!("{} from {runtime} refused: {e:#}", request.tool),
                );
                let _ = reply.send(PrepareReply::Deny {
                    reason: reasons.unknown_operation.clone(),
                });
                return;
            }
        };
        let Some(turn) = self.turn.as_mut() else {
            return;
        };

        // A retry of the same call with the same arguments is the same operation: the digest
        // leaves out the id and the turn.
        let retry = (turn.approvals.ops.iter_mut().rev()).find(|existing| {
            existing.tool_call_id == request.tool_call_id && existing.op.digest() == op.digest()
        });
        if let Some(existing) = retry {
            match &mut existing.state {
                OpState::Held { reply: waiting } | OpState::Asking { reply: waiting, .. } => {
                    *waiting = reply;
                }
                OpState::Permitted { permit, .. } => {
                    let _ = reply.send(PrepareReply::Proceed {
                        operation: existing.op.id().to_owned(),
                        permit: permit.clone(),
                    });
                }
                OpState::Claimed => {
                    let _ = reply.send(PrepareReply::Deny {
                        reason: wire_name(&Code::AlreadyDispatched),
                    });
                }
                OpState::Closed { reply: answer } => {
                    let _ = reply.send(answer.clone());
                }
            }
            return;
        }

        let assessment = policy::assess(&op);
        let id = op.id().to_owned();
        self.log.info(
            Component::Engine,
            format!("{runtime} asks to use {} (operation {id})", request.tool),
        );
        let scoring = self.start_scoring(&op, runtime, &request.tool, generation);
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        turn.approvals.ops.push(GateOp {
            assessment,
            scoring,
            prediction: None,
            op,
            naming,
            staged: Vec::new(),
            tool: request.tool,
            tool_call_id: request.tool_call_id,
            shown,
            deadline,
            expires_at_ms: now_ms()
                + deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis() as i64,
            state: OpState::Held { reply },
        });
        if matches!(turn.approvals.intent, Intent::Deferred(_)) {
            self.begin_intent();
        }
        self.start_naming();
        let waits = (self.turn.as_ref()).is_some_and(|t| {
            matches!(t.approvals.intent, Intent::Pending)
                || t.approvals.op(&id).is_some_and(GateOp::waits)
        });
        if !waits {
            self.decide_operation(&id);
        }
    }

    /// Ask the local model what each site a held browser step waits for is about, once per
    /// site, off the loop. Not while the owner's request is being read: both use the agent's
    /// model, which answers one call at a time, so a naming would spend its short timeout
    /// waiting.
    fn start_naming(&mut self) {
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        if matches!(turn.approvals.intent, Intent::Pending) {
            return;
        }
        let wanted: Vec<PageQuery> = (turn.approvals.ops.iter())
            .filter_map(|gate| gate.naming.as_ref())
            .map(|naming| naming.query.clone())
            .collect();
        let timeout = self.config.settings.engine().page_subject.timeout;
        for PageQuery { site, question } in wanted {
            if !self.naming.insert(site.clone()) {
                continue;
            }
            let namer = self.page_namer.clone();
            let answered = site.clone();
            self.spawn_task(
                async move {
                    let result = match tokio::time::timeout(timeout, namer.name(question)).await {
                        Ok(Ok(subject)) => Ok(subject),
                        Ok(Err(error)) => Err(failure_code(&error)),
                        Err(_) => Err(wire_name(&Failure::Timeout)),
                    };
                    super::TaskMsg::PageSubject {
                        site: answered,
                        result,
                    }
                },
                move |_| super::TaskMsg::PageSubject {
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
    pub(super) fn on_page_subject(&mut self, site: String, result: Result<String, String>) {
        self.naming.remove(&site);
        let result = result.and_then(|subject| {
            (PAGE_SUBJECT.subjects().contains(&subject))
                .then_some(subject)
                .ok_or_else(|| wire_name(&Failure::InvalidReply))
        });
        let subject = match result {
            Ok(subject) => {
                self.page_subjects.insert(site.clone(), subject.clone());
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
        let answered: Subjects = [(site.clone(), subject)].into_iter().collect();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let mut named = Vec::new();
        for gate in turn.approvals.ops.iter_mut() {
            if !(gate.naming.as_ref()).is_some_and(|naming| naming.query.site == site) {
                continue;
            }
            let Some(naming) = gate.naming.take() else {
                continue;
            };
            let derived = facts::derive(
                gate.op.runtime(),
                &naming.request,
                &naming.workspace,
                &naming.pages,
                &answered,
            );
            let id = gate.op.id().to_owned();
            // The same id, turn and arguments: only the page's facts are new.
            if let Ok(op) = Operation::new(
                id.clone(),
                gate.op.context().clone(),
                derived.facts,
                naming.request.arguments,
            ) {
                gate.assessment = policy::assess(&op);
                gate.op = op;
                gate.shown = derived.shown;
            }
            named.push(id);
        }
        if matches!(turn.approvals.intent, Intent::Pending) {
            return;
        }
        named.retain(|id| turn.approvals.op(id).is_some_and(|g| !g.waits()));
        for id in named {
            self.decide_operation(&id);
        }
    }

    /// Commands can arrive in the same tick as a disconnect. Recheck before
    /// publishing another question or saving the answer.
    fn gate_waiting(&mut self, id: &str) -> bool {
        let Some(gate) = self.turn.as_ref().and_then(|t| t.approvals.op(id)) else {
            return false;
        };
        let (OpState::Held { reply } | OpState::Asking { reply, .. }) = &gate.state else {
            return false;
        };
        if reply.is_closed() {
            self.on_gate_left();
            return false;
        }
        if gate.deadline <= Instant::now() {
            self.close_operation(id, Refuse::Deny(TOOL_FACTS.reasons.expired.clone()), None);
            return false;
        }
        true
    }

    /// Decide a held operation.
    fn decide_operation(&mut self, id: &str) {
        if !self.gate_waiting(id) {
            return;
        }
        let owner = self.owner();
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        let approvals = &turn.approvals;
        let Some(gate) = approvals.op(id) else {
            return;
        };
        let op = &gate.op;
        let coverage = match &approvals.intent {
            Intent::Ready { input, candidates } => {
                policy::match_intent(candidates, input, op, &approvals.consumed)
            }
            _ => Coverage::none(op),
        };
        let saved = self
            .store()
            .map(|s| s.list(&owner, &self.host_id, now_ms()));
        let (saved, store_ok) = match saved {
            Some(Ok(saved)) => (saved, true),
            Some(Err(e)) => {
                self.log.warn(Component::Engine, format!("{e}"));
                (Vec::new(), false)
            }
            None => (Vec::new(), false),
        };
        let (ids, grants): (Vec<GrantId>, Vec<policy::Grant>) =
            saved.into_iter().map(|s| (s.id, s.grant)).unzip();
        let category = gate.assessment.category.clone();
        let unestablished = facts::unestablished(op);
        let joined = policy::join(&gate.assessment, gate.prediction.as_ref());
        if joined.added() {
            self.log.info(
                Component::Engine,
                format!("the local permission model adds a check to operation {id}"),
            );
        }
        let ruling = policy::decide_gate(op, &joined, &coverage, &grants);

        // The authority behind every required kind not left to ask, and the owner's requests
        // it spends.
        let Ruling { decision, met } = ruling;
        let spends: Vec<usize> = (coverage.requests.iter())
            .filter(|(kind, _)| met.contains(&(*kind, Basis::Request)))
            .map(|(_, at)| *at)
            .collect();
        let authority: Vec<(Kind, Authority)> = (met.into_iter())
            .map(|(kind, basis)| match basis {
                Basis::Request => (kind, Authority::OwnerRequest),
                Basis::Grant(at) => (kind, Authority::Grant(ids[at].clone())),
            })
            .collect();
        if let Some(turn) = self.turn.as_mut() {
            turn.approvals.consumed.extend(spends);
        }

        match decision {
            Decision::Deny(reason) => {
                let source = if reason == Reason::OwnerProhibited {
                    Source::OwnerRequest
                } else {
                    Source::Policy
                };
                self.close_operation(
                    id,
                    Refuse::Deny(wire_name(&reason)),
                    Some(Audit {
                        kind: None,
                        category,
                        source,
                        verdict: Verdict::Denied,
                        reason: Some(AuditReason::Policy(reason)),
                        check: None,
                    }),
                );
            }
            Decision::Pause(reason) => self.close_operation(
                id,
                Refuse::Pause(wire_name(&reason)),
                Some(Audit {
                    kind: None,
                    category,
                    source: Source::Policy,
                    verdict: Verdict::Denied,
                    reason: Some(AuditReason::Policy(reason)),
                    check: None,
                }),
            ),
            Decision::Proceed => {
                if unestablished
                    && let Some(gate) = self.turn.as_ref().and_then(|t| t.approvals.op(id))
                {
                    self.audit(
                        &gate.op,
                        Audit {
                            kind: None,
                            category,
                            source: Source::Policy,
                            verdict: Verdict::Allowed,
                            reason: Some(AuditReason::Policy(Reason::UnestablishedResource)),
                            check: None,
                        },
                    );
                }
                self.begin_operation(id, authority, store_ok)
            }
            Decision::Ask(_) if !store_ok => self.close_operation(
                id,
                Refuse::Pause(TOOL_FACTS.reasons.store_unavailable.clone()),
                None,
            ),
            Decision::Ask(checks) => self.ask_operation(id, checks, authority),
        }
    }

    /// Hold gate operation `id` until the owner answers `checks`; `authority` covers the rest.
    fn ask_operation(&mut self, id: &str, checks: Vec<Check>, authority: Vec<(Kind, Authority)>) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let approvals = &mut turn.approvals;
        let Some(gate) = approvals.ops.iter_mut().find(|g| g.op.id() == id) else {
            return;
        };
        let OpState::Held { reply } = std::mem::replace(
            &mut gate.state,
            OpState::Closed {
                reply: PrepareReply::Deny {
                    reason: TOOL_FACTS.reasons.cancelled.clone(),
                },
            },
        ) else {
            return;
        };
        gate.state = OpState::Asking {
            reply,
            pending: checks.into(),
            authority,
        };
        self.ask_next(id);
    }

    /// End a gate operation without running it.
    fn close_operation(&mut self, id: &str, refuse: Refuse, audit: Option<Audit>) {
        let answer = refuse.reply();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let Some(gate) = turn.approvals.op_mut(id) else {
            return;
        };
        gate.scoring = None;
        let previous = std::mem::replace(
            &mut gate.state,
            OpState::Closed {
                reply: answer.clone(),
            },
        );
        match previous {
            OpState::Held { reply } | OpState::Asking { reply, .. } => {
                let _ = reply.send(answer);
            }
            OpState::Permitted {
                memory_only: false, ..
            } => {
                if let Some(store) = self.store()
                    && let Err(e) = store.cancel(id, now_ms())
                {
                    self.log.warn(Component::Engine, format!("{e}"));
                }
            }
            _ => {}
        }
        if let Some(audit) = audit
            && let Some(gate) = self.turn.as_ref().and_then(|t| t.approvals.op(id))
        {
            self.audit(&gate.op, audit);
        }
        self.drop_questions_of(id);
    }

    /// Record `id` as pending on `authority` and let the gate proceed once.
    ///
    /// Grants staged by Remember are saved only when that record commits and the gate claims
    /// the permit. A refusal, a store failure, a dropped receiver or no reply saves nothing.
    fn begin_operation(&mut self, id: &str, authority: Vec<(Kind, Authority)>, store_ok: bool) {
        if !self.gate_waiting(id) {
            return;
        }
        let reasons = &TOOL_FACTS.reasons;
        let Some(gate) = self.turn.as_ref().and_then(|t| t.approvals.op(id)) else {
            return;
        };
        let joined = policy::join(&gate.assessment, gate.prediction.as_ref());
        let checks: Vec<(Kind, CheckSource)> = (authority.iter())
            .filter_map(|(kind, _)| joined.source(*kind).map(|source| (*kind, source)))
            .collect();
        let begun = match self.store() {
            Some(store) if store_ok => Some(store.begin_checked(
                &gate.op,
                &gate.assessment.category,
                &authority,
                &checks,
                store.policy_version(),
                now_ms(),
            )),
            _ => None,
        };
        let memory_only = match begun {
            Some(Ok(_)) => false,
            Some(Err(Refusal::Refused(code))) => {
                self.close_operation(id, Refuse::Deny(wire_name(&code)), None);
                return;
            }
            Some(Err(Refusal::Unavailable(e))) => {
                self.log.warn(Component::Engine, format!("{e}"));
                true
            }
            None => true,
        };
        if memory_only && !authority.is_empty() {
            // Protected work needs a durable record of its authority.
            self.close_operation(id, Refuse::Pause(reasons.store_unavailable.clone()), None);
            return;
        }
        let permit = new_id();
        let expires = Instant::now() + self.approval_timeout();
        let Some(gate) = self.turn.as_mut().and_then(|t| t.approvals.op_mut(id)) else {
            return;
        };
        let previous = std::mem::replace(
            &mut gate.state,
            OpState::Permitted {
                permit: permit.clone(),
                expires,
                memory_only,
            },
        );
        self.drop_questions_of(id);
        if let OpState::Held { reply } | OpState::Asking { reply, .. } = previous
            && reply
                .send(PrepareReply::Proceed {
                    operation: id.to_owned(),
                    permit,
                })
                .is_err()
        {
            self.close_operation(id, Refuse::Deny(TOOL_FACTS.reasons.withdrawn.clone()), None);
        }
    }

    /// A successful claim proves the runtime received the permit for this exact operation.
    fn save_staged(&mut self, staged: &[NewGrant]) {
        if staged.is_empty() {
            return;
        }
        let Some(store) = self.store() else {
            return;
        };
        if let Err(e) = store.remember(staged, now_ms()) {
            self.log
                .warn(Component::Engine, format!("permission not saved: {e}"));
            return;
        }
        self.refresh_grants();
    }

    fn drop_questions_of(&mut self, id: &str) {
        if let Some(turn) = &mut self.turn {
            turn.approvals
                .questions
                .retain(|q| !matches!(&q.asks, Asks::Check { op, .. } if op == id));
        }
    }

    /// Ask the owner about the first remaining check of gate operation `id`.
    fn ask_next(&mut self, id: &str) {
        if !self.gate_waiting(id) {
            return;
        }
        let max = self.config.settings.engine().approvals.limits.max_pending;
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        let Some(gate) = turn.approvals.op(id) else {
            return;
        };
        let OpState::Asking { pending, .. } = &gate.state else {
            return;
        };
        let Some(check) = pending.front().cloned() else {
            return;
        };
        if turn.approvals.questions.len() >= max {
            self.overflow();
            return;
        }
        let deadline = gate.deadline;
        let view = self.gate_view(turn, gate, &check, ApprovalKey(new_id()));
        self.audit(
            &gate.op,
            Audit {
                kind: Some(check.kind),
                category: check.category.clone(),
                source: Source::Prompt,
                verdict: Verdict::Requested,
                reason: Some(AuditReason::Policy(check.reason)),
                check: Some(check.source),
            },
        );
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        turn.approvals.questions.push(Question {
            view,
            deadline,
            asks: Asks::Check {
                op: id.to_owned(),
                check,
            },
        });
    }

    pub(super) fn on_claim(
        &mut self,
        runtime: RuntimeKind,
        generation: u64,
        request: ClaimRequest,
    ) -> ClaimReply {
        let reasons = &TOOL_FACTS.reasons;
        let refused = |reason: &str| ClaimReply::Refused {
            reason: reason.to_owned(),
        };
        let live = self.turn.as_ref().is_some_and(|turn| {
            turn.generation == generation
                && turn.runtime == runtime
                && !turn.cancelling
                && self.closing.is_none()
        });
        if !live {
            return refused(&reasons.no_active_turn);
        }
        let Some(gate) = self
            .turn
            .as_ref()
            .and_then(|t| t.approvals.op(&request.operation))
        else {
            return refused(&reasons.unknown_operation);
        };
        let id = gate.op.id().to_owned();
        let (memory_only, expires) = match &gate.state {
            OpState::Permitted {
                permit,
                expires,
                memory_only,
            } => {
                if *permit != request.permit {
                    return refused(&reasons.wrong_permit);
                }
                (*memory_only, *expires)
            }
            OpState::Claimed => return refused(&wire_name(&Code::AlreadyDispatched)),
            _ => return refused(&reasons.wrong_permit),
        };
        let digest = match gate.op.digest_of(&request.arguments) {
            Ok(digest) => digest,
            Err(error) => {
                self.log.warn(
                    Component::Engine,
                    format!("operation {id} claim refused: {error}"),
                );
                return refused(&reasons.store_unavailable);
            }
        };
        if expires <= Instant::now() {
            let _ = self.store().map(|s| s.expire(&id, now_ms()));
            self.set_state(
                &id,
                OpState::Closed {
                    reply: PrepareReply::Deny {
                        reason: reasons.expired.clone(),
                    },
                },
            );
            return refused(&reasons.expired);
        }
        if memory_only {
            if digest != gate.op.digest() {
                return refused(&wire_name(&Code::DigestChanged));
            }
            self.memory_only.insert(id.clone());
            self.set_state(&id, OpState::Claimed);
            return ClaimReply::Claimed {
                idempotency_key: id,
            };
        }
        let Some(store) = self.store() else {
            return refused(&reasons.store_unavailable);
        };
        match store.claim_dispatch(&id, &digest, now_ms()) {
            Ok(permit) => {
                let key = permit.idempotency_key().to_owned();
                self.set_state(&id, OpState::Claimed);
                ClaimReply::Claimed {
                    idempotency_key: key,
                }
            }
            Err(Refusal::Refused(code)) => {
                if code != Code::DigestChanged {
                    self.set_state(
                        &id,
                        OpState::Closed {
                            reply: PrepareReply::Deny {
                                reason: wire_name(&code),
                            },
                        },
                    );
                }
                self.log.info(
                    Component::Engine,
                    format!("operation {id} claim refused: {}", wire_name(&code)),
                );
                refused(&wire_name(&code))
            }
            Err(Refusal::Unavailable(e)) => {
                self.log.warn(Component::Engine, format!("{e}"));
                refused(&reasons.store_unavailable)
            }
        }
    }

    fn set_state(&mut self, id: &str, state: OpState) {
        if let Some(gate) = self.turn.as_mut().and_then(|t| t.approvals.op_mut(id)) {
            gate.state = state;
        }
    }

    /// Record what a gate observed. Returns whether it was recorded.
    fn on_complete(&mut self, request: CompleteRequest) -> bool {
        self.learn_pages(&request);
        if self.memory_only.remove(&request.operation) {
            return true;
        }
        let outcome = match request.outcome {
            Outcome::Completed => Observed::Completed {
                provider_ref: request.provider_ref,
            },
            Outcome::Failed => Observed::Failed {
                no_effect: request.no_effect.unwrap_or(false),
            },
            Outcome::Unknown => Observed::Unknown,
        };
        let Some(store) = self.store() else {
            return false;
        };
        match store.record_outcome(&request.operation, outcome, now_ms()) {
            Ok(()) => true,
            Err(e) => {
                self.log.warn(
                    Component::Engine,
                    format!(
                        "outcome of operation {} not recorded: {e}",
                        request.operation
                    ),
                );
                false
            }
        }
    }

    /// After a browser step of this turn: the addresses its call opened and its reply lists.
    fn learn_pages(&mut self, request: &CompleteRequest) {
        let Some(gate) = (self.turn.as_ref()).and_then(|t| t.approvals.op(&request.operation))
        else {
            return;
        };
        let Some(connection) = self.running().map(|r| r.conn.id()) else {
            return;
        };
        let op = &gate.op;
        let runtime = op.runtime();
        if !facts::is_browser_tool(runtime, &gate.tool) {
            return;
        }
        // Page ids belong to one server, which lives as long as the runtime's connection.
        self.pages
            .retain(|(kind, conn), _| *kind != runtime || *conn == connection);
        self.pages.entry((runtime, connection)).or_default().learn(
            runtime,
            &gate.tool,
            op.parameters(),
            request.outcome == Outcome::Completed,
            request.reply.as_deref(),
        );
    }

    // -----------------------------------------------------------------------------------------
    // Native challenges
    // -----------------------------------------------------------------------------------------

    pub(super) fn on_native_request(&mut self, request: PermissionRequest) {
        let max = self.config.settings.engine().approvals.limits.max_pending;
        let conn = self.running().map(|r| r.conn.clone());
        let answer = |reply: PermissionReply| {
            if let Some(conn) = &conn {
                let _ = conn.resolve_permission(&request.key, reply);
            }
        };
        let Some(turn) = self.turn.as_ref() else {
            return answer(PermissionReply::Cancelled);
        };
        let live = matches!(&turn.phase, TurnPhase::Streaming { session_id, .. } if *session_id == request.session_id)
            && !turn.cancelling
            && self.closing.is_none();
        if !live {
            return answer(PermissionReply::Cancelled);
        }
        if turn.approvals.questions.len() >= max {
            answer(PermissionReply::Cancelled);
            self.overflow();
            return;
        }
        let deadline = Instant::now() + self.approval_timeout();
        let view = self.native_view(turn, &request, ApprovalKey(new_id()), deadline);
        if let Some(turn) = &mut self.turn {
            turn.approvals.questions.push(Question {
                view,
                deadline,
                asks: Asks::Native {
                    allow: allow_once(&request),
                    refusal: refusal(&request),
                    key: request.key,
                },
            });
        }
    }

    /// The runtime stopped waiting for `key` (it was answered `cancelled`).
    pub(super) fn on_native_withdrawn(&mut self, key: RequestKey) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let approvals = &mut turn.approvals;
        if let Some(index) = approvals
            .questions
            .iter()
            .position(|q| matches!(&q.asks, Asks::Native { key: k, .. } if *k == key))
        {
            approvals.questions.remove(index);
            approvals.interrupted = true;
        }
    }

    // -----------------------------------------------------------------------------------------
    // The owner's answers
    // -----------------------------------------------------------------------------------------

    pub(super) fn resolve_permission(&mut self, key: ApprovalKey, decision: OwnerDecision) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let approvals = &mut turn.approvals;
        let Some(at) = approvals
            .questions
            .iter()
            .position(|q| q.view.request == key)
        else {
            return;
        };
        if !approvals.questions[at]
            .view
            .choices
            .iter()
            .any(|c| c.decision == decision)
        {
            // Not one of the offered choices: the question stays open.
            return;
        }
        let question = approvals.questions.remove(at);
        match question.asks {
            Asks::Check { op, check } => {
                self.answer_check(&op, check, decision, question.view.expires_at_ms)
            }
            Asks::Native {
                key,
                allow,
                refusal,
            } => {
                let reply = match allow {
                    Some(option) if decision == OwnerDecision::Approve => {
                        PermissionReply::Selected(option)
                    }
                    _ => refusal,
                };
                let delivered = self
                    .running()
                    .is_some_and(|runtime| runtime.conn.resolve_permission(&key, reply).is_ok());
                if !delivered && let Some(turn) = &mut self.turn {
                    // A queued click can race the runtime withdrawing its request.
                    turn.approvals.interrupted = true;
                }
            }
        }
    }

    fn answer_check(&mut self, id: &str, check: Check, decision: OwnerDecision, expires: i64) {
        if !self.gate_waiting(id) {
            return;
        }
        let reasons = &TOOL_FACTS.reasons;
        if decision == OwnerDecision::Decline {
            self.close_operation(
                id,
                Refuse::Deny(reasons.declined.clone()),
                Some(Audit {
                    kind: Some(check.kind),
                    category: check.category.clone(),
                    source: Source::Prompt,
                    verdict: Verdict::Denied,
                    reason: Some(AuditReason::Policy(check.reason)),
                    check: Some(check.source),
                }),
            );
            return;
        }
        // Prompt authority is one-time for this call. A remembered grant stays staged until the
        // whole operation is approved, recorded and claimed.
        let remembered = if decision == OwnerDecision::Remember && check.remember {
            let owner = self.owner();
            let host = self.host_id.clone();
            self.turn
                .as_ref()
                .and_then(|t| t.approvals.op(id))
                .map(|gate| {
                    let op = &gate.op;
                    NewGrant {
                        owner,
                        host,
                        account: op.account().map(str::to_owned),
                        account_label: (op.account().map(str::to_owned))
                            .or_else(|| op.resource().domain.clone()),
                        category: check.category.clone(),
                        kind: check.kind,
                        selector: op.resource().domain.clone().map(policy::Selector::Domain),
                        operation: (check.kind == Kind::Action).then(|| op.effect().kind()),
                        risk: check.risk,
                    }
                })
        } else {
            None
        };
        let done = {
            let Some(gate) = self.turn.as_mut().and_then(|t| t.approvals.op_mut(id)) else {
                return;
            };
            let OpState::Asking {
                pending, authority, ..
            } = &mut gate.state
            else {
                return;
            };
            if let Some(grant) = remembered {
                gate.staged.push(grant);
            }
            pending.pop_front();
            authority.push((
                check.kind,
                Authority::PromptResponse {
                    expires_at_ms: expires,
                },
            ));
            pending.is_empty().then(|| std::mem::take(authority))
        };
        match done {
            Some(authority) => self.begin_operation(id, authority, self.store().is_some()),
            None => self.ask_next(id),
        }
    }

    pub(super) fn revoke_grant(&mut self, grant: String) {
        use crate::api::RevokeOutcome;
        let write = self.store().ok_or(()).and_then(|store| {
            store
                .revoke(&GrantId::from(grant.clone()), now_ms())
                .map_err(|e| {
                    self.log
                        .warn(Component::Engine, format!("withdrawing permission: {e}"));
                })
        });
        // A committed write confirms removal even if refreshing the other grants fails.
        if write.is_ok() {
            self.snap.grants.retain(|g| g.id != grant);
        }
        let outcome = match write {
            Err(()) => RevokeOutcome::Failed {
                message: TEXT.revoke_failed.clone(),
            },
            Ok(false) => RevokeOutcome::Absent,
            Ok(true) if self.refresh_grants() => RevokeOutcome::Revoked,
            Ok(true) => RevokeOutcome::RefreshFailed {
                message: TEXT.refresh_failed.clone(),
            },
        };
        self.emit(Event::GrantRevoked { grant, outcome });
    }

    // -----------------------------------------------------------------------------------------
    // The local classifier
    // -----------------------------------------------------------------------------------------

    /// Load the classifier the engine was given, off the loop. Until it is ready, and for good
    /// if it fails, the decision table alone decides.
    pub(super) fn start_classifier(&mut self) {
        use super::ClassifierSource;
        use crate::api::ClassifierStatus;
        match self.classifier_source.take() {
            None | Some(ClassifierSource::Absent) => {
                self.snap.classifier =
                    ClassifierStatus::Unavailable(String::from("this host was started without it"));
            }
            Some(ClassifierSource::Ready(scorer)) => {
                self.classifier = Some(scorer);
                self.snap.classifier = ClassifierStatus::Ready;
            }
            Some(ClassifierSource::Packaged) => {
                let settings = self.config.settings.classifier().clone();
                let data_dir = self.config.data_dir.clone();
                let library_dir = (self.config.classifier_library.clone())
                    .unwrap_or_else(|| settings.library_dir(&data_dir));
                self.snap.classifier = ClassifierStatus::Starting;
                self.spawn_task(
                    async move {
                        let loaded = tokio::task::spawn_blocking(move || {
                            super::classifier::start(&settings, &data_dir, &library_dir)
                        })
                        .await;
                        let result = match loaded {
                            Ok(Ok(classifier)) => {
                                let description = classifier.describe();
                                let scorer: std::sync::Arc<dyn super::classifier::Score> =
                                    std::sync::Arc::new(classifier);
                                Ok((scorer, description))
                            }
                            Ok(Err(e)) => Err(e.to_string()),
                            Err(e) => Err(format!("loading stopped: {e}")),
                        };
                        super::TaskMsg::ClassifierStarted { result }
                    },
                    |panic| super::TaskMsg::ClassifierStarted {
                        result: Err(format!("loading panicked: {panic}")),
                    },
                );
            }
        }
    }

    pub(super) fn on_classifier_started(
        &mut self,
        result: Result<(std::sync::Arc<dyn super::classifier::Score>, String), String>,
    ) {
        use crate::api::ClassifierStatus;
        match result {
            Ok((scorer, description)) => {
                self.log.info(
                    Component::Engine,
                    format!("the local permission model is ready: {description}"),
                );
                self.classifier = Some(scorer);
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
    fn start_scoring(
        &mut self,
        op: &Operation,
        runtime: RuntimeKind,
        tool: &str,
        generation: u64,
    ) -> Option<Scoring> {
        // Contract words only: never a path, an address, a page's subject or the owner's words.
        let vector = match super::classifier::projection::project(op.facts()) {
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
        // The live suites' capture (`tests/support/permission_capture.rs`) reads this line back,
        // whether or not the classifier is running.
        self.log.debug(
            Component::Engine,
            format!(
                "classifier inputs {}",
                serde_json::json!({
                    "operation": op.id(),
                    "runtime": runtime,
                    "tool": tool,
                    "features": vector,
                })
            ),
        );
        let scorer = self.classifier.clone()?;
        let timeout = self.config.settings.classifier().timeout;
        let operation = op.id().to_owned();
        let failed = operation.clone();
        let task = self.spawn_task(
            async move {
                let result = match tokio::time::timeout(timeout, scorer.score(vector)).await {
                    Ok(result) => result,
                    Err(_) => Err(String::from("no answer in time")),
                };
                super::TaskMsg::Classified {
                    generation,
                    operation,
                    result,
                }
            },
            move |panic| super::TaskMsg::Classified {
                generation,
                operation: failed,
                result: Err(format!("scoring panicked: {panic}")),
            },
        );
        Some(Scoring(task))
    }

    /// The classifier answered for operation `id` of turn `generation`. An answer for another
    /// turn, for an operation already decided or after its timeout is dropped. A failure leaves
    /// the table's answer.
    pub(super) fn on_classified(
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
        let intent_pending = matches!(turn.approvals.intent, Intent::Pending);
        let Some(gate) = turn.approvals.op_mut(id) else {
            return;
        };
        if gate.scoring.take().is_none() || !matches!(gate.state, OpState::Held { .. }) {
            return;
        }
        match result {
            Ok(prediction) => {
                self.log.debug(
                    Component::Engine,
                    format!("operation {id}: the local permission model says {prediction:?}"),
                );
                gate.prediction = Some(prediction);
            }
            Err(reason) => self.log.info(
                Component::Engine,
                format!(
                    "no answer from the local permission model for operation {id} ({reason}), \
                     so the decision table alone decides"
                ),
            ),
        }
        if !intent_pending && !gate.waits() {
            self.decide_operation(id);
        }
    }

    // -----------------------------------------------------------------------------------------
    // Intent
    // -----------------------------------------------------------------------------------------

    /// Keep what the owner wrote in the interactive turn, to read when its first native step
    /// arrives ([`begin_intent`](Self::begin_intent)).
    ///
    /// Every interactive turn that uses a native tool is read; scheduled turns never reach here.
    /// Extraction shares the agent's model, which answers one request at a time, so starting it
    /// with the turn would delay the agent's first reply by the whole extraction. A turn that
    /// uses no native tool needs no extraction at all.
    pub(super) fn defer_intent(&mut self, text: String, selections: Vec<Selection>) {
        let settings = &self.config.settings.engine().intent;
        let input = OwnerInput { text, selections };
        let size = input.text.len()
            + input
                .selections
                .iter()
                .map(|s| s.label.len() + s.document.as_ref().map_or(0, String::len))
                .sum::<usize>();
        if size > settings.limits.max_request_bytes {
            self.log.info(
                Component::Engine,
                "this request is too long to read; ordinary permission checks apply",
            );
            return;
        }
        let turn = self
            .turn
            .as_mut()
            .expect("intent is kept for an admitted turn");
        turn.approvals.intent = Intent::Deferred(input);
    }

    /// Start extracting what the owner asked for, off the loop, at the turn's first native step.
    ///
    /// The turn's steps wait until extraction answers or its timeout passes. A verified match
    /// may cover a requested step once and a matched prohibition denies it; any failure leaves
    /// ordinary policy in force. The call is cancelled when the turn is retired, and a result
    /// that arrives afterwards is ignored.
    fn begin_intent(&mut self) {
        let conn_id = self.running().map(|r| r.conn.id());
        let timeout = self.config.settings.engine().intent.timeout;
        let extractor = self.intent.clone();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let Intent::Deferred(input) = std::mem::take(&mut turn.approvals.intent) else {
            return;
        };
        let generation = turn.generation;
        let message = move |result| super::TaskMsg::Intent {
            generation,
            conn_id,
            result,
        };
        let task = self.spawn_task(
            async move {
                let result =
                    match tokio::time::timeout(timeout, extractor.extract(input.clone())).await {
                        Ok(Ok(candidates)) => Ok((input, candidates)),
                        Ok(Err(error)) => Err(failure_code(&error)),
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
        turn.approvals.extraction = Some(IntentExtraction(task));
        turn.approvals.intent = Intent::Pending;
    }

    pub(super) fn on_intent(
        &mut self,
        generation: u64,
        conn_id: Option<u64>,
        result: Result<(OwnerInput, Candidates), String>,
    ) {
        let current = self.running().map(|r| r.conn.id());
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if turn.generation != generation
            || current != conn_id
            || turn.approvals.extraction.take().is_none()
        {
            return;
        }
        let checked = result.and_then(|(input, candidates)| match candidates.validate(&input) {
            Ok(()) => Ok((input, candidates)),
            Err(_) => Err(wire_name(&Failure::InvalidEvidence)),
        });
        turn.approvals.intent = match checked {
            Ok((input, candidates)) => Intent::Ready { input, candidates },
            Err(reason) => {
                // Only the reason code: never the owner's text or the model's reply.
                self.log.info(
                    Component::Engine,
                    format!(
                        "could not read what was asked in this turn ({reason}); ordinary \
                         permission checks apply"
                    ),
                );
                Intent::None
            }
        };
        self.start_naming();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let held: Vec<String> = (turn.approvals.ops.iter())
            .filter(|g| matches!(g.state, OpState::Held { .. }) && !g.waits())
            .map(|g| g.op.id().to_owned())
            .collect();
        for id in held {
            self.decide_operation(&id);
        }
    }

    // -----------------------------------------------------------------------------------------
    // Deadlines and lifetime
    // -----------------------------------------------------------------------------------------

    /// Too many questions at once: stop the turn and deny everything still waiting.
    pub(super) fn overflow(&mut self) {
        if let Some(turn) = self.turn.as_mut() {
            turn.approvals.interrupted = true;
            turn.approvals
                .end_error
                .get_or_insert_with(|| TEXT.turn_errors.too_many_questions.clone());
        }
        self.log.warn(
            Component::Engine,
            "too many permission questions at once; stopping the turn",
        );
        self.retire_approvals(&TOOL_FACTS.reasons.too_many_questions, Code::Cancelled);
        self.cancel_turn();
    }

    /// Expire every question whose deadline passed, which stops the turn.
    pub(super) fn expire_approvals(&mut self) {
        let now = Instant::now();
        let expired = self
            .turn
            .as_ref()
            .and_then(|t| t.approvals.deadline())
            .is_some_and(|deadline| deadline <= now);
        if !expired {
            return;
        }
        if let Some(turn) = self.turn.as_mut() {
            turn.approvals.interrupted = true;
            turn.approvals
                .end_error
                .get_or_insert_with(|| TEXT.turn_errors.expired.clone());
        }
        self.log.info(
            Component::Engine,
            "a permission question was not answered in time; stopping the turn",
        );
        self.retire_approvals(&TOOL_FACTS.reasons.expired, Code::AuthorityExpired);
        self.cancel_turn();
    }

    /// Gates that hung up while waiting: their operations end, and their questions with them.
    pub(super) fn on_gate_left(&mut self) {
        let left: Vec<String> = self
            .turn
            .as_ref()
            .map(|turn| {
                (turn.approvals.ops.iter())
                    .filter(|g| match &g.state {
                        OpState::Held { reply } | OpState::Asking { reply, .. } => {
                            reply.is_closed()
                        }
                        _ => false,
                    })
                    .map(|g| g.op.id().to_owned())
                    .collect()
            })
            .unwrap_or_default();
        for id in left {
            if let Some(turn) = self.turn.as_mut()
                && turn
                    .approvals
                    .op(&id)
                    .is_some_and(|op| matches!(op.state, OpState::Asking { .. }))
            {
                turn.approvals.interrupted = true;
            }
            let category = self
                .turn
                .as_ref()
                .and_then(|t| t.approvals.op(&id))
                .map(|g| g.assessment.category.clone());
            self.close_operation(
                &id,
                Refuse::Deny(TOOL_FACTS.reasons.withdrawn.clone()),
                category.map(|category| Audit {
                    kind: None,
                    category,
                    source: Source::Policy,
                    verdict: Verdict::Denied,
                    reason: Some(AuditReason::Store(Code::Cancelled)),
                    check: None,
                }),
            );
        }
    }

    /// Stop issuing grants: every waiting gate is denied, every unclaimed permit cancelled and
    /// every native request answered `cancelled`. Called when the turn is cancelled or ends.
    pub(super) fn cancel_approvals(&mut self) {
        self.retire_approvals(&TOOL_FACTS.reasons.cancelled, Code::Cancelled);
    }

    fn retire_approvals(&mut self, reason: &str, code: Code) {
        let conn = self.running().map(|r| r.conn.clone());
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let approvals = &mut turn.approvals;
        // Cancel the calls and discard any result already queued.
        approvals.extraction = None;
        approvals.intent = Intent::None;
        for gate in approvals.ops.iter_mut() {
            gate.scoring = None;
        }
        if !approvals.questions.is_empty() {
            approvals.interrupted = true;
        }
        for question in approvals.questions.drain(..) {
            if let Asks::Native { key, .. } = question.asks
                && let Some(conn) = &conn
            {
                let _ = conn.resolve_permission(&key, PermissionReply::Cancelled);
            }
        }
        let closing: Vec<String> = (approvals.ops.iter())
            .filter(|g| {
                matches!(
                    g.state,
                    OpState::Held { .. } | OpState::Asking { .. } | OpState::Permitted { .. }
                )
            })
            .map(|g| g.op.id().to_owned())
            .collect();
        for id in closing {
            let audit = self
                .turn
                .as_ref()
                .and_then(|t| t.approvals.op(&id))
                .and_then(|g| {
                    matches!(g.state, OpState::Held { .. } | OpState::Asking { .. }).then(|| {
                        Audit {
                            kind: None,
                            category: g.assessment.category.clone(),
                            source: Source::Policy,
                            verdict: Verdict::Denied,
                            reason: Some(AuditReason::Store(code)),
                            check: None,
                        }
                    })
                });
            self.close_operation(&id, Refuse::Deny(reason.to_owned()), audit);
        }
    }
}
