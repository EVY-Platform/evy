//! The approval state: every native tool call of the active turn is decided before it runs, and
//! the owner answers the questions that needs from the desktop.
//!
//! - **Gate calls.** A runtime's gate sends `prepare` before a tool runs. The engine turns the
//!   call into policy facts ([`super::facts`]), builds one immutable [`Operation`] with a
//!   host-issued id (a retry of the same tool call with the same arguments keeps it), assesses
//!   it, matches it against what the owner asked for in this turn (each match is consumed once),
//!   looks up saved grants and decides. Proceed records the operation as pending with the
//!   authority each check relies on and answers with a one-time permit; deny and pause are
//!   recorded and answered at once; a question holds the gate's call until the owner answers,
//!   the question expires, the gate hangs up, or the turn is stopped, switched or shut down.
//!   `claim` spends the permit against the final arguments (any change is refused) and
//!   `complete` records what happened, even after the turn ended.
//! - **Questions.** One question per check, access before action. Approve counts once for this
//!   operation; Remember (offered only when the decision table allows remembering) also saves a
//!   grant; Decline denies. A shell command other than the contract's read-only ones is asked
//!   about every time and never remembered. Questions are display data ([`ApprovalView`]); the
//!   reply handles stay here. At most the configured number wait at once: one more stops the
//!   turn and denies everything still waiting, granting nothing.
//! - **Native challenges.** A runtime's own `session/request_permission` for an effect the gate
//!   already had permitted is answered with its narrowest allowing option (allow once, never
//!   allow always). One for an operation still waiting on the owner is answered with the owner's
//!   answer. Any other becomes a question of its own: Approve selects allow once and also counts
//!   as the owner's answer for the gate's `prepare` of the same effect, so one effect is never
//!   asked about twice. Every native request gets exactly one answer.
//! - **Lifetime.** All of this belongs to the turn. Stop, expiry, overflow, a switch's drain
//!   (questions stay answerable until the turn ends) and shutdown retire it: waiting gates are
//!   denied, permits not yet claimed are cancelled in the store, native requests are answered
//!   `cancelled`, and a reply that still ends normally afterwards is not committed. Expiry and
//!   overflow end the turn with a message in its chat, scheduled turns included.
//! - **Privacy.** Arguments, previews, recipients and amounts are never logged or serialized;
//!   `Debug` shows ids and states only.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::LazyLock;

use async_trait::async_trait;
use serde::Deserialize;
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::Core;
use super::facts::{self, Derived, Shell, Shown, TOOL_FACTS};
use super::grants::{GrantId, NewGrant, PermissionStore};
use super::intent::{Candidates, IntentExtractor, OwnerInput, Selection};
use super::operations::{
    AuditReason, Authority, Code, Event as Audit, Outcome as Observed, Refusal, Source, Verdict,
};
use super::policy::{
    self, AccessLabel, ActionLabel, Category, Check, Coverage, Decision, Kind, Operation, Reason,
    Recurrence, Risk, TaskSource, TurnContext,
};
use super::turn::TurnPhase;
use crate::acp::{PermissionOptionKind, PermissionReply, PermissionRequest, RequestKey, ToolKind};
use crate::api::{
    ApprovalChoice, ApprovalFact, ApprovalKey, ApprovalKind, ApprovalRisk, ApprovalView, Event,
    OwnerDecision, PromptSelection,
};
use crate::config::{Component, IntentMode};
use crate::contracts::{fill, wire_name};
use crate::record::{new_id, now_ms};
use crate::runtime::RuntimeKind;
use crate::tools::permissions::{
    ClaimReply, ClaimRequest, CompleteRequest, ExecutorRequest, Outcome, PreflightRequest,
    PrepareReply,
};

// ---------------------------------------------------------------------------------------------
// Owner-facing text
// ---------------------------------------------------------------------------------------------

/// `config/contracts/approval-text.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ApprovalText {
    pub questions: Questions,
    pub native: NativeTexts,
    pub choices: ChoiceLabels,
    pub remember_explanation: String,
    pub clipped_explanation: String,
    pub labels: FactLabels,
    /// The first line of a question's details: which runtime asked with which tool.
    pub details: String,
    pub recurrence: BTreeMap<String, String>,
    pub list_separator: String,
    /// What each category is about, as the owner would say it.
    pub subjects: BTreeMap<String, String>,
    pub turn_errors: TurnErrors,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Questions {
    pub page: QuestionText,
    pub submit: QuestionText,
    pub send: QuestionText,
    pub pay: QuestionText,
    pub command: QuestionText,
    pub access: QuestionText,
    pub action: QuestionText,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct QuestionText {
    pub question: String,
    pub explanation: String,
    pub approve: String,
    pub remembers: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeTexts {
    pub edit: NativeText,
    pub delete: NativeText,
    pub execute: NativeText,
    pub read: NativeText,
    pub other: NativeText,
    pub explanation: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeText {
    pub question: String,
    pub approve: String,
    pub category: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChoiceLabels {
    pub remember: String,
    pub decline: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FactLabels {
    pub site: String,
    pub page: String,
    pub recipients: String,
    pub amount: String,
    pub billing: String,
    pub command: String,
    pub folder: String,
    pub file: String,
    pub step: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TurnErrors {
    pub expired: String,
    pub too_many_questions: String,
}

pub(crate) static TEXT: LazyLock<ApprovalText> = LazyLock::new(|| {
    crate::config::defaults::embedded(
        "config/contracts/approval-text.json",
        include_str!("../../../../config/contracts/approval-text.json"),
    )
});

// ---------------------------------------------------------------------------------------------
// Turn-local state
// ---------------------------------------------------------------------------------------------

/// What the owner asked for in this turn, as far as extraction got.
#[derive(Default)]
pub(super) enum Intent {
    /// No extraction: a scheduled turn, an input too large, or it failed or ran out of time.
    #[default]
    None,
    /// Extraction runs; gate calls wait for it.
    Pending,
    Ready {
        input: OwnerInput,
        candidates: Candidates,
    },
}

/// The approval state of the active turn.
#[derive(Default)]
pub(super) struct Approvals {
    ops: Vec<GateOp>,
    /// Unresolved questions, oldest first.
    questions: Vec<Question>,
    /// Native requests still waiting for an answer.
    natives: Vec<Native>,
    /// Native challenges the owner approved before the gate asked about the same effect.
    native_grants: Vec<NativeGrant>,
    pub intent: Intent,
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
            .field("natives", &self.natives.len())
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

/// One gate call of this turn.
struct GateOp {
    op: Operation,
    tool: String,
    tool_call_id: String,
    category: Category,
    assessment: policy::Assessment,
    derived: Derived,
    state: OpState,
}

enum OpState {
    /// Waiting for intent extraction before deciding.
    Held {
        reply: oneshot::Sender<PrepareReply>,
    },
    /// Waiting for the owner.
    Asking {
        reply: oneshot::Sender<PrepareReply>,
        /// Checks still to answer, the one asked first.
        pending: VecDeque<Check>,
        authority: Vec<(Kind, Authority)>,
        /// The question currently asked about it.
        asked: Option<ApprovalKey>,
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
    /// A native challenge without an operation (yet).
    Native { key: RequestKey },
}

struct Question {
    key: ApprovalKey,
    view: ApprovalView,
    deadline: Instant,
    asks: Asks,
    /// Gate operations that wait on a native question for the same effect.
    linked: Vec<String>,
}

struct Native {
    request: PermissionRequest,
    /// The gate operation for the same effect, when there is one.
    op: Option<String>,
}

/// A native challenge the owner approved: it also answers the gate's call for the same effect.
struct NativeGrant {
    session: String,
    tool_call_id: String,
    shown: Vec<String>,
    expires_at_ms: i64,
}

/// Whether a native request concerns the gate operation `op`: the same session, and the same
/// tool call or text naming the same command, path or address.
fn concerns(request: &PermissionRequest, op: &GateOp) -> bool {
    request.session_id == op.op.session()
        && (request.tool_call_id == op.tool_call_id
            || names(
                &[
                    request.preview.as_str(),
                    request.title.as_deref().unwrap_or(""),
                ],
                &op.derived.fingerprints,
            ))
}

fn names(texts: &[&str], fingerprints: &[String]) -> bool {
    fingerprints
        .iter()
        .map(|f| f.trim())
        .filter(|f| !f.is_empty())
        .any(|f| texts.iter().any(|text| text.contains(f)))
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

fn approval_kind(kind: Kind) -> ApprovalKind {
    match kind {
        Kind::Access => ApprovalKind::Access,
        Kind::Action => ApprovalKind::Action,
    }
}

fn approval_risk(risk: Risk) -> ApprovalRisk {
    match risk {
        Risk::Low => ApprovalRisk::Low,
        Risk::Medium => ApprovalRisk::Medium,
        Risk::High => ApprovalRisk::High,
    }
}

/// `text` cut to at most `max` bytes on a character boundary.
fn clip(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

/// The kinds a decision needs authority for, as [`policy::decide`] lists them.
fn required(assessment: &policy::Assessment, shell: &Shell) -> Vec<Kind> {
    if matches!(shell, Shell::Command { .. }) {
        return vec![Kind::Action];
    }
    let mut kinds = Vec::new();
    if assessment.access == AccessLabel::Sensitive {
        kinds.push(Kind::Access);
    }
    if assessment.action == ActionLabel::Consequential
        || (kinds.is_empty() && assessment.risk.is_some_and(|r| r >= Risk::Medium))
    {
        kinds.push(Kind::Action);
    }
    kinds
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
        let json = (self.0)(&input.text).ok_or_else(|| anyhow::anyhow!("no extraction"))?;
        Candidates::parse(&json)
    }
}

impl Core {
    /// Open the permission store, settle what a previous run left pending, and show the saved
    /// grants. On failure ordinary work goes on and every protected step pauses.
    pub(super) fn open_permissions(&mut self) {
        let settings = &self.config.settings.engine().permissions;
        match PermissionStore::open(&self.config.layout(), settings) {
            Ok(store) => {
                match store.recover(now_ms()) {
                    Ok(recovered) => self.log.info(
                        Component::Engine,
                        format!(
                            "permission store ready: {} expired and {} left unknown after the \
                             last run",
                            recovered.expired, recovered.unknown
                        ),
                    ),
                    Err(e) => self
                        .log
                        .warn(Component::Engine, format!("recovering permissions: {e}")),
                }
                self.permissions = Some(store);
            }
            Err(e) => self.log.error(
                Component::Engine,
                format!("the permission store could not open, so protected steps pause: {e}"),
            ),
        }
        self.refresh_grants();
    }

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
    pub(super) fn refresh_grants(&mut self) {
        let owner = self.owner();
        let views = self.store().map(|store| store.views(&owner, &self.host_id));
        match views {
            Some(Ok(views)) => self.snap.grants = views,
            Some(Err(e)) => self.log.warn(Component::Engine, format!("{e}")),
            None => self.snap.grants.clear(),
        }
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
            } => self.on_prepare(runtime, generation, request, reply),
            ExecutorRequest::Claim {
                runtime,
                generation,
                request,
                reply,
            } => {
                let answer = self.on_claim(runtime, generation, request);
                let _ = reply.send(answer);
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
    ) {
        let reasons = &TOOL_FACTS.reasons;
        if reply.is_closed() {
            return;
        }
        let Some(context) = self.live_context(runtime, generation, &request.session_id) else {
            let _ = reply.send(PrepareReply::Deny {
                reason: reasons.no_active_turn.clone(),
            });
            return;
        };
        let workspace = self.adapter(runtime).describe().session_cwd;
        let derived = facts::derive(runtime, &request, &workspace);
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let approvals = &mut turn.approvals;

        // A retry of the same call with the same arguments is the same operation.
        let retry = approvals.ops.iter_mut().rev().find(|existing| {
            existing.tool_call_id == request.tool_call_id
                && Operation::new(
                    existing.op.id(),
                    context.clone(),
                    derived.facts.clone(),
                    request.arguments.clone(),
                )
                .is_ok_and(|same| same.digest() == existing.op.digest())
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

        let op = match Operation::new(new_id(), context, derived.facts.clone(), request.arguments) {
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
        let assessment = policy::assess(&op);
        let id = op.id().to_owned();
        self.log.info(
            Component::Engine,
            format!("{runtime} asks to use {} (operation {id})", request.tool),
        );
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        turn.approvals.ops.push(GateOp {
            category: assessment.category.clone(),
            assessment,
            op,
            tool: request.tool,
            tool_call_id: request.tool_call_id,
            derived,
            state: OpState::Held { reply },
        });
        if !matches!(turn.approvals.intent, Intent::Pending) {
            self.decide_operation(&id);
        }
    }

    /// What the current owner request covers for `op`, and which extracted requests each kind
    /// would spend.
    fn coverage(&self, op: &Operation) -> (Coverage, BTreeMap<Kind, Vec<usize>>) {
        let mut spent = BTreeMap::new();
        let Some(turn) = self.turn.as_ref() else {
            return (Coverage::none(op), spent);
        };
        let approvals = &turn.approvals;
        let Intent::Ready { input, candidates } = &approvals.intent else {
            return (Coverage::none(op), spent);
        };
        let remaining = Candidates {
            requests: (candidates.requests.iter().enumerate())
                .filter(|(i, _)| !approvals.consumed.contains(i))
                .map(|(_, r)| r.clone())
                .collect(),
            ..candidates.clone()
        };
        let coverage = policy::match_intent(&remaining, input, op);
        for (i, request) in candidates.requests.iter().enumerate() {
            if approvals.consumed.contains(&i) {
                continue;
            }
            let one = Candidates {
                requests: vec![request.clone()],
                ..candidates.clone()
            };
            for kind in policy::match_intent(&one, input, op).kinds {
                spent.entry(kind).or_insert_with(Vec::new).push(i);
            }
        }
        (coverage, spent)
    }

    /// Decide a held operation.
    fn decide_operation(&mut self, id: &str) {
        let Some(gate) = self.turn.as_ref().and_then(|t| t.approvals.op(id)) else {
            return;
        };
        let op = gate.op.clone();
        let assessment = gate.assessment.clone();
        let shell = gate.derived.shell.clone();
        let (coverage, spent) = self.coverage(&op);
        let owner = self.owner();
        let saved = self.store().map(|s| s.list(&owner, &self.host_id));
        let (saved, store_ok) = match saved {
            Some(Ok(saved)) => (saved, true),
            Some(Err(e)) => {
                self.log.warn(Component::Engine, format!("{e}"));
                (Vec::new(), false)
            }
            None => (Vec::new(), false),
        };
        let grants: Vec<policy::Grant> = saved.iter().map(|s| s.grant.clone()).collect();
        let requested = coverage.operation == op.id()
            && !coverage.mismatch
            && op.source() == TaskSource::Interactive;
        let decision = match &shell {
            Shell::Command { .. } => {
                if coverage.prohibited {
                    Decision::Deny(Reason::OwnerProhibited)
                } else if requested && coverage.kinds.contains(&Kind::Action) {
                    Decision::Proceed
                } else {
                    Decision::Ask(vec![Check {
                        kind: Kind::Action,
                        category: assessment.category.clone(),
                        risk: Risk::Medium,
                        remember: false,
                        reason: Reason::ConsequentialAction,
                    }])
                }
            }
            _ => policy::decide(&op, &assessment, &coverage, &grants),
        };

        // The authority behind every required kind not left to ask.
        let asked: BTreeSet<Kind> = match &decision {
            Decision::Ask(checks) => checks.iter().map(|c| c.kind).collect(),
            _ => BTreeSet::new(),
        };
        let mut authority = Vec::new();
        let mut spends = BTreeSet::new();
        if matches!(decision, Decision::Proceed | Decision::Ask(_)) {
            for kind in required(&assessment, &shell) {
                if asked.contains(&kind) {
                    continue;
                }
                if requested && coverage.kinds.contains(&kind) {
                    authority.push((kind, Authority::OwnerRequest));
                    spends.extend(spent.get(&kind).into_iter().flatten().copied());
                } else if let Some(grant) = (saved.iter())
                    .filter(|_| assessment.risk < Some(Risk::High))
                    .find(|s| s.grant.covers(&op, &assessment.category, kind))
                {
                    authority.push((kind, Authority::Grant(grant.id.clone())));
                }
            }
        }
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
                        category: assessment.category.clone(),
                        source,
                        verdict: Verdict::Denied,
                        reason: Some(AuditReason::Policy(reason)),
                    }),
                );
            }
            Decision::Pause(reason) => self.close_operation(
                id,
                Refuse::Pause(wire_name(&reason)),
                Some(Audit {
                    kind: None,
                    category: assessment.category.clone(),
                    source: Source::Policy,
                    verdict: Verdict::Denied,
                    reason: Some(AuditReason::Policy(reason)),
                }),
            ),
            Decision::Proceed => self.begin_operation(id, authority, store_ok),
            Decision::Ask(_) if !store_ok => self.close_operation(
                id,
                Refuse::Pause(TOOL_FACTS.reasons.store_unavailable.clone()),
                None,
            ),
            Decision::Ask(checks) => {
                // The owner already approved this effect through the runtime's own question.
                let now = now_ms();
                let expires_at_ms = now + self.approval_timeout().as_millis() as i64;
                let preapproved = self.turn.as_mut().and_then(|turn| {
                    let gate = turn.approvals.op(id)?;
                    let at = turn.approvals.native_grants.iter().position(|g| {
                        g.expires_at_ms > now
                            && g.session == gate.op.session()
                            && (g.tool_call_id == gate.tool_call_id
                                || names(
                                    &g.shown.iter().map(String::as_str).collect::<Vec<_>>(),
                                    &gate.derived.fingerprints,
                                ))
                    })?;
                    Some(turn.approvals.native_grants.remove(at))
                });
                if preapproved.is_some() {
                    authority.extend(
                        (checks.iter())
                            .map(|c| (c.kind, Authority::PromptResponse { expires_at_ms })),
                    );
                    self.begin_operation(id, authority, store_ok);
                    return;
                }
                // A native question for the same effect already waits: answer both at once.
                let waiting = self.turn.as_ref().and_then(|turn| {
                    let gate = turn.approvals.op(id)?;
                    turn.approvals.questions.iter().find_map(|q| match &q.asks {
                        Asks::Native { key } => (turn.approvals.natives.iter())
                            .any(|n| {
                                &n.request.key == key
                                    && n.op.is_none()
                                    && concerns(&n.request, gate)
                            })
                            .then(|| (q.key.clone(), key.clone())),
                        Asks::Check { .. } => None,
                    })
                });
                let Some(turn) = self.turn.as_mut() else {
                    return;
                };
                let Some(gate) = turn.approvals.op_mut(id) else {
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
                let linked = waiting.is_some();
                gate.state = OpState::Asking {
                    reply,
                    pending: checks.into(),
                    authority,
                    asked: waiting.as_ref().map(|(question, _)| question.clone()),
                };
                if let Some((question, native)) = waiting {
                    let approvals = &mut turn.approvals;
                    if let Some(q) = approvals.questions.iter_mut().find(|q| q.key == question) {
                        q.linked.push(id.to_owned());
                    }
                    if let Some(n) = approvals
                        .natives
                        .iter_mut()
                        .find(|n| n.request.key == native)
                    {
                        n.op = Some(id.to_owned());
                    }
                }
                if !linked {
                    self.ask_next(id);
                }
            }
        }
    }

    /// End a gate operation without running it, and answer its native requests with a refusal.
    fn close_operation(&mut self, id: &str, refuse: Refuse, audit: Option<Audit>) {
        let answer = refuse.reply();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let Some(gate) = turn.approvals.op_mut(id) else {
            return;
        };
        let previous = std::mem::replace(
            &mut gate.state,
            OpState::Closed {
                reply: answer.clone(),
            },
        );
        let op = gate.op.clone();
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
        if let Some(audit) = audit {
            self.audit(&op, audit);
        }
        self.answer_natives(id, false);
        self.drop_questions_of(id);
    }

    /// Record `id` as pending on `authority` and let the gate proceed once.
    fn begin_operation(&mut self, id: &str, authority: Vec<(Kind, Authority)>, store_ok: bool) {
        let reasons = &TOOL_FACTS.reasons;
        let Some(gate) = self.turn.as_ref().and_then(|t| t.approvals.op(id)) else {
            return;
        };
        let (op, category) = (gate.op.clone(), gate.category.clone());
        let begun = match self.store() {
            Some(store) if store_ok => {
                Some(store.begin(&op, &category, &authority, store.policy_version(), now_ms()))
            }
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
        if let OpState::Held { reply } | OpState::Asking { reply, .. } = previous {
            let _ = reply.send(PrepareReply::Proceed {
                operation: id.to_owned(),
                permit,
            });
        }
        self.answer_natives(id, true);
        self.drop_questions_of(id);
    }

    /// Answer every native request waiting on gate operation `id`.
    fn answer_natives(&mut self, id: &str, allow: bool) {
        let conn = self.running().map(|r| r.conn.clone());
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let natives = &mut turn.approvals.natives;
        let (answer, keep): (Vec<Native>, Vec<Native>) = std::mem::take(natives)
            .into_iter()
            .partition(|n| n.op.as_deref() == Some(id));
        *natives = keep;
        for native in answer {
            let reply = match allow_once(&native.request) {
                Some(option) if allow => PermissionReply::Selected(option),
                _ => refusal(&native.request),
            };
            if let Some(conn) = &conn {
                let _ = conn.resolve_permission(&native.request.key, reply);
            }
        }
    }

    /// Retire the questions that only concern gate operation `id`.
    fn drop_questions_of(&mut self, id: &str) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let approvals = &mut turn.approvals;
        let natives = &approvals.natives;
        approvals.questions.retain(|q| match &q.asks {
            Asks::Check { op, .. } => op != id,
            // A native question stays while its request still waits.
            Asks::Native { key } => natives.iter().any(|n| n.request.key == *key),
        });
    }

    /// Ask the owner about the first remaining check of gate operation `id`.
    fn ask_next(&mut self, id: &str) {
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
        let key = ApprovalKey(new_id());
        let view = self.gate_view(turn, gate, &check, key.clone());
        let op = gate.op.clone();
        let deadline = Instant::now() + self.approval_timeout();
        self.audit(
            &op,
            Audit {
                kind: Some(check.kind),
                category: check.category.clone(),
                source: Source::Prompt,
                verdict: Verdict::Requested,
                reason: Some(AuditReason::Policy(check.reason)),
            },
        );
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if let Some(OpState::Asking { asked, .. }) = turn.approvals.op_mut(id).map(|g| &mut g.state)
        {
            *asked = Some(key.clone());
        }
        turn.approvals.questions.push(Question {
            key,
            view,
            deadline,
            asks: Asks::Check {
                op: id.to_owned(),
                check,
            },
            linked: Vec::new(),
        });
    }

    /// Bytes of details every other waiting question already shows.
    fn details_budget(&self, turn: &super::turn::Turn) -> usize {
        let limits = &self.config.settings.engine().approvals.limits;
        let used: usize = turn
            .approvals
            .questions
            .iter()
            .map(|q| q.view.details.len())
            .sum();
        limits.preview_bytes.saturating_sub(used).min(
            self.config
                .settings
                .engine()
                .acp
                .limits
                .permission_preview_bytes,
        )
    }

    fn gate_view(
        &self,
        turn: &super::turn::Turn,
        gate: &GateOp,
        check: &Check,
        key: ApprovalKey,
    ) -> ApprovalView {
        let text = &*TEXT;
        let labels = &text.labels;
        let subject = (text.subjects.get(check.category.as_str()))
            .or_else(|| text.subjects.get(Category::unknown().as_str()))
            .cloned()
            .unwrap_or_default();
        let fact = |label: &str, value: String| ApprovalFact {
            label: label.to_owned(),
            value,
        };
        let (template, values, effect): (&QuestionText, Vec<(&str, String)>, Vec<ApprovalFact>) =
            match (&gate.derived.shown, check.kind) {
                (Shown::Page { site, url }, Kind::Access) => (
                    &text.questions.page,
                    vec![("site", site.clone())],
                    vec![
                        fact(&labels.site, site.clone()),
                        fact(&labels.page, url.clone()),
                    ],
                ),
                (Shown::Payment { site, terms }, _) => {
                    let amount = String::from(terms.amount.clone());
                    let recurrence = (text.recurrence.get(&wire_name(&terms.recurrence)))
                        .cloned()
                        .unwrap_or_else(|| wire_name(&terms.recurrence));
                    (
                        &text.questions.pay,
                        vec![
                            ("site", site.clone()),
                            ("amount", amount.clone()),
                            ("currency", terms.currency.clone()),
                            ("recurrence", recurrence.clone()),
                        ],
                        vec![
                            fact(&labels.site, site.clone()),
                            fact(&labels.amount, format!("{amount} {}", terms.currency)),
                            fact(&labels.billing, recurrence),
                        ],
                    )
                }
                (Shown::Form { site, recipients }, Kind::Action) if !recipients.is_empty() => {
                    let list = recipients.join(&text.list_separator);
                    (
                        &text.questions.send,
                        vec![("site", site.clone()), ("recipients", list.clone())],
                        vec![
                            fact(&labels.site, site.clone()),
                            fact(&labels.recipients, list),
                        ],
                    )
                }
                (Shown::Form { site, .. }, Kind::Action) => (
                    &text.questions.submit,
                    vec![("site", site.clone())],
                    vec![fact(&labels.site, site.clone())],
                ),
                (Shown::Form { site, .. }, Kind::Access) => (
                    &text.questions.page,
                    vec![("site", site.clone())],
                    vec![fact(&labels.site, site.clone())],
                ),
                (Shown::Command { command, folder }, _) => (
                    &text.questions.command,
                    vec![("folder", folder.clone())],
                    vec![
                        fact(&labels.command, command.clone()),
                        fact(&labels.folder, folder.clone()),
                    ],
                ),
                (shown, kind) => {
                    let effect = match shown {
                        Shown::File { path } => vec![fact(&labels.file, path.clone())],
                        Shown::Page { site, url } => vec![
                            fact(&labels.site, site.clone()),
                            fact(&labels.page, url.clone()),
                        ],
                        _ => Vec::new(),
                    };
                    let template = match kind {
                        Kind::Access => &text.questions.access,
                        Kind::Action => &text.questions.action,
                    };
                    (template, vec![("subject", subject.clone())], effect)
                }
            };
        let values: Vec<(&str, &str)> = values.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let arguments = serde_json::to_string_pretty(gate.op.parameters()).unwrap_or_default();
        let header = fill(
            &text.details,
            &[
                ("runtime", gate.op.runtime().display_name()),
                ("tool", gate.tool.as_str()),
            ],
        );
        let (details, clipped) = clip(&format!("{header}\n{arguments}"), self.details_budget(turn));
        let remember = check.remember && !clipped;
        let mut explanation = fill(&template.explanation, &values);
        if remember {
            explanation = format!("{explanation} {}", text.remember_explanation);
        }
        if clipped {
            explanation = format!("{explanation} {}", text.clipped_explanation);
        }
        let mut choices = Vec::new();
        if !clipped {
            choices.push(ApprovalChoice {
                decision: OwnerDecision::Approve,
                label: template.approve.clone(),
            });
        }
        if remember {
            choices.push(ApprovalChoice {
                decision: OwnerDecision::Remember,
                label: text.choices.remember.clone(),
            });
        }
        choices.push(ApprovalChoice {
            decision: OwnerDecision::Decline,
            label: text.choices.decline.clone(),
        });
        ApprovalView {
            request: key,
            conversation_id: turn.conversation_id.clone(),
            runtime: gate.op.runtime(),
            scheduled: turn.scheduled.is_some(),
            kind: approval_kind(check.kind),
            risk: approval_risk(check.risk),
            category: check.category.as_str().to_owned(),
            remembers: remember.then(|| fill(&template.remembers, &values)),
            question: fill(&template.question, &values),
            explanation,
            effect,
            details,
            details_clipped: clipped,
            choices,
            expires_at_ms: now_ms() + self.approval_timeout().as_millis() as i64,
        }
    }

    fn native_view(
        &self,
        turn: &super::turn::Turn,
        request: &PermissionRequest,
        key: ApprovalKey,
    ) -> ApprovalView {
        let text = &*TEXT;
        let native = match request.kind {
            Some(ToolKind::Edit | ToolKind::Move) => &text.native.edit,
            Some(ToolKind::Delete) => &text.native.delete,
            Some(ToolKind::Execute) => &text.native.execute,
            Some(ToolKind::Read | ToolKind::Search) => &text.native.read,
            _ => &text.native.other,
        };
        let kind = match request.kind {
            Some(ToolKind::Read | ToolKind::Search) => ApprovalKind::Access,
            _ => ApprovalKind::Action,
        };
        let header = fill(
            &text.details,
            &[
                ("runtime", turn.runtime.display_name()),
                ("tool", request.title.as_deref().unwrap_or_default()),
            ],
        );
        let (details, clipped) = clip(
            &format!("{header}\n{}", request.preview),
            self.details_budget(turn),
        );
        let clipped = clipped || request.preview_clipped;
        let mut explanation = text.native.explanation.clone();
        let mut choices = Vec::new();
        if clipped {
            explanation = format!("{explanation} {}", text.clipped_explanation);
        } else if allow_once(request).is_some() {
            choices.push(ApprovalChoice {
                decision: OwnerDecision::Approve,
                label: native.approve.clone(),
            });
        }
        choices.push(ApprovalChoice {
            decision: OwnerDecision::Decline,
            label: text.choices.decline.clone(),
        });
        let effect = (request.title.clone())
            .map(|title| ApprovalFact {
                label: text.labels.step.clone(),
                value: title,
            })
            .into_iter()
            .collect();
        ApprovalView {
            request: key,
            conversation_id: turn.conversation_id.clone(),
            runtime: turn.runtime,
            scheduled: turn.scheduled.is_some(),
            kind,
            risk: ApprovalRisk::Medium,
            category: native.category.clone(),
            remembers: None,
            question: native.question.clone(),
            explanation,
            effect,
            details,
            details_clipped: clipped,
            choices,
            expires_at_ms: now_ms() + self.approval_timeout().as_millis() as i64,
        }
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
        let binds = gate.op.binds(&request.arguments);
        let digest = if binds {
            gate.op.digest().to_owned()
        } else {
            policy::canonical_digest(&request.arguments)
        };
        let (memory_only, expired) = match &gate.state {
            OpState::Permitted {
                permit,
                expires,
                memory_only,
            } => {
                if *permit != request.permit {
                    return refused(&reasons.wrong_permit);
                }
                (*memory_only, *expires <= Instant::now())
            }
            OpState::Claimed => return refused(&wire_name(&Code::AlreadyDispatched)),
            _ => return refused(&reasons.wrong_permit),
        };
        if expired {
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
            if !binds {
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
                self.log
                    .info(Component::Engine, format!("operation {id} dispatched"));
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
                    format!("operation {id} not dispatched: {}", wire_name(&code)),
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
        let matched = (turn.approvals.ops.iter().rev()).find(|gate| concerns(&request, gate));
        let key_text = request.key.to_string();
        if let Some(gate) = matched {
            let id = gate.op.id().to_owned();
            match &gate.state {
                OpState::Permitted { .. } | OpState::Claimed => {
                    let reply = allow_once(&request)
                        .map_or_else(|| refusal(&request), PermissionReply::Selected);
                    self.log.info(
                        Component::Engine,
                        format!("native request {key_text} answered for operation {id}"),
                    );
                    return answer(reply);
                }
                OpState::Closed { .. } => return answer(refusal(&request)),
                OpState::Held { .. } | OpState::Asking { .. } => {
                    if let Some(turn) = self.turn.as_mut() {
                        turn.approvals.natives.push(Native {
                            request,
                            op: Some(id),
                        });
                    }
                    return;
                }
            }
        }
        // Nothing the gate asked about: the owner decides.
        if turn.approvals.questions.len() >= max {
            answer(PermissionReply::Cancelled);
            self.overflow();
            return;
        }
        let key = ApprovalKey(new_id());
        let view = self.native_view(turn, &request, key.clone());
        let deadline = Instant::now() + self.approval_timeout();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        turn.approvals.questions.push(Question {
            key,
            view,
            deadline,
            asks: Asks::Native {
                key: request.key.clone(),
            },
            linked: Vec::new(),
        });
        turn.approvals.natives.push(Native { request, op: None });
    }

    /// The runtime stopped waiting for `key` (it was answered `cancelled`).
    pub(super) fn on_native_withdrawn(&mut self, key: RequestKey) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let approvals = &mut turn.approvals;
        approvals.natives.retain(|n| n.request.key != key);
        let Some(at) = (approvals.questions.iter())
            .position(|q| matches!(&q.asks, Asks::Native { key: k } if *k == key))
        else {
            return;
        };
        // Gate operations that waited on this question are asked about on their own.
        let linked = approvals.questions.remove(at).linked;
        for id in linked {
            if let Some(OpState::Asking { asked, .. }) = self
                .turn
                .as_mut()
                .and_then(|t| t.approvals.op_mut(&id))
                .map(|g| &mut g.state)
            {
                *asked = None;
            }
            self.ask_next(&id);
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
        let Some(at) = approvals.questions.iter().position(|q| q.key == key) else {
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
        let expires_at_ms = now_ms() + self.approval_timeout().as_millis() as i64;
        match question.asks {
            Asks::Check { op, check } => self.answer_check(&op, check, decision, expires_at_ms),
            Asks::Native { key } => {
                self.answer_native(key, question.linked, decision, expires_at_ms)
            }
        }
    }

    fn answer_check(&mut self, id: &str, check: Check, decision: OwnerDecision, expires: i64) {
        let reasons = &TOOL_FACTS.reasons;
        let Some(gate) = self.turn.as_ref().and_then(|t| t.approvals.op(id)) else {
            return;
        };
        let op = gate.op.clone();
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
                }),
            );
            return;
        }
        if decision == OwnerDecision::Remember && check.remember {
            let new = NewGrant {
                owner: self.owner(),
                host: self.host_id.clone(),
                account: op.account().map(str::to_owned),
                account_label: op.resource().domain.clone(),
                category: check.category.clone(),
                kind: check.kind,
                selector: None,
                operation: (check.kind == Kind::Action).then(|| op.effect().kind()),
                risk: check.risk,
            };
            if let Some(store) = self.store() {
                match store.grant(&new, now_ms()) {
                    Ok(_) => {}
                    Err(e) => self
                        .log
                        .warn(Component::Engine, format!("permission not saved: {e}")),
                }
            }
            self.refresh_grants();
        }
        let done = {
            let Some(gate) = self.turn.as_mut().and_then(|t| t.approvals.op_mut(id)) else {
                return;
            };
            let OpState::Asking {
                pending,
                authority,
                asked,
                ..
            } = &mut gate.state
            else {
                return;
            };
            pending.pop_front();
            authority.push((
                check.kind,
                Authority::PromptResponse {
                    expires_at_ms: expires,
                },
            ));
            *asked = None;
            pending.is_empty().then(|| std::mem::take(authority))
        };
        match done {
            Some(authority) => self.begin_operation(id, authority, self.store().is_some()),
            None => self.ask_next(id),
        }
    }

    fn answer_native(
        &mut self,
        key: RequestKey,
        linked: Vec<String>,
        decision: OwnerDecision,
        expires: i64,
    ) {
        let reasons = &TOOL_FACTS.reasons;
        let conn = self.running().map(|r| r.conn.clone());
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let approve = decision == OwnerDecision::Approve;
        let native = (turn.approvals.natives.iter())
            .position(|n| n.request.key == key)
            .map(|at| turn.approvals.natives.remove(at));
        if let Some(native) = &native {
            let reply = match allow_once(&native.request) {
                Some(option) if approve => PermissionReply::Selected(option),
                _ => refusal(&native.request),
            };
            if let Some(conn) = &conn {
                let _ = conn.resolve_permission(&key, reply);
            }
        }
        if let Some(native) = native.filter(|_| approve && linked.is_empty()) {
            turn.approvals.native_grants.push(NativeGrant {
                session: native.request.session_id.clone(),
                tool_call_id: native.request.tool_call_id.clone(),
                shown: [
                    Some(native.request.preview.clone()),
                    native.request.title.clone(),
                ]
                .into_iter()
                .flatten()
                .collect(),
                expires_at_ms: expires,
            });
        }
        for id in linked {
            if !approve {
                self.close_operation(&id, Refuse::Deny(reasons.declined.clone()), None);
                continue;
            }
            let authority = {
                let Some(gate) = self.turn.as_mut().and_then(|t| t.approvals.op_mut(&id)) else {
                    continue;
                };
                let OpState::Asking {
                    pending, authority, ..
                } = &mut gate.state
                else {
                    continue;
                };
                let mut all = std::mem::take(authority);
                all.extend(pending.drain(..).map(|c| {
                    (
                        c.kind,
                        Authority::PromptResponse {
                            expires_at_ms: expires,
                        },
                    )
                }));
                all
            };
            self.begin_operation(&id, authority, self.store().is_some());
        }
    }

    pub(super) fn revoke_grant(&mut self, grant: String) {
        let revoked = self
            .store()
            .map(|store| store.revoke(&GrantId::from(grant), now_ms()));
        match revoked {
            Some(Ok(true)) => self
                .log
                .info(Component::Engine, "a saved permission was withdrawn"),
            Some(Ok(false)) => {}
            Some(Err(e)) => self.log.warn(Component::Engine, format!("{e}")),
            None => {}
        }
        self.refresh_grants();
    }

    pub(super) fn show_permission_history(&mut self) {
        let limit = self
            .config
            .settings
            .engine()
            .permissions
            .limits
            .history_rows;
        let history = match self.store().map(|store| store.history(limit)) {
            Some(Ok(history)) => history,
            Some(Err(e)) => {
                self.log.warn(Component::Engine, format!("{e}"));
                Vec::new()
            }
            None => Vec::new(),
        };
        self.emit(Event::PermissionHistory(history));
    }

    // -----------------------------------------------------------------------------------------
    // Intent
    // -----------------------------------------------------------------------------------------

    /// Start extracting what the owner asked for, off the loop, for the turn `generation`.
    pub(super) fn start_intent(
        &mut self,
        generation: u64,
        text: String,
        selections: Vec<Selection>,
    ) {
        let settings = self.config.settings.engine().intent.clone();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let input = OwnerInput { text, selections };
        let size = input.text.len()
            + (input.selections.iter())
                .map(|s| s.label.len() + s.document.as_ref().map_or(0, String::len))
                .sum::<usize>();
        if size > settings.limits.max_request_bytes {
            // The request cannot be extracted whole: nothing is covered by inference.
            turn.approvals.intent = Intent::None;
            return;
        }
        match settings.mode {
            IntentMode::Off => {
                turn.approvals.intent = Intent::None;
                return;
            }
            IntentMode::Shadow => {
                // Measure without relying on it: decisions never wait for or use the result,
                // and only aggregate counts are logged.
                turn.approvals.intent = Intent::None;
                let extractor = self.intent.clone();
                let log = self.log.clone();
                let work =
                    async move {
                        let line =
                            match tokio::time::timeout(settings.timeout, extractor.extract(input))
                                .await
                            {
                                Ok(Ok(c)) => format!(
                                    "shadow intent: {} requests, {} exclusions, {} unresolved",
                                    c.requests.len(),
                                    c.exclusions.len(),
                                    c.unresolved.len()
                                ),
                                Ok(Err(_)) => "shadow intent: extraction failed".to_owned(),
                                Err(_) => "shadow intent: extraction timed out".to_owned(),
                            };
                        log.debug(Component::Engine, line);
                    };
                tokio::spawn(work);
                return;
            }
            IntentMode::Enforce => {}
        }
        turn.approvals.intent = Intent::Pending;
        let extractor = self.intent.clone();
        let conn_id = self.running().map(|r| r.conn.id());
        let work = async move {
            let result = tokio::time::timeout(settings.timeout, extractor.extract(input.clone()))
                .await
                .ok()
                .and_then(Result::ok)
                .map(|candidates| (input, candidates));
            super::TaskMsg::Intent {
                generation,
                conn_id,
                result,
            }
        };
        self.spawn_task(work, move |_| super::TaskMsg::Intent {
            generation,
            conn_id,
            result: None,
        });
    }

    pub(super) fn on_intent(
        &mut self,
        generation: u64,
        conn_id: Option<u64>,
        result: Option<(OwnerInput, Candidates)>,
    ) {
        let current = self.running().map(|r| r.conn.id());
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if turn.generation != generation
            || current != conn_id
            || !matches!(turn.approvals.intent, Intent::Pending)
        {
            return;
        }
        turn.approvals.intent = match result {
            Some((input, candidates)) if candidates.validate(&input).is_ok() => {
                Intent::Ready { input, candidates }
            }
            _ => Intent::None,
        };
        let held: Vec<String> = (turn.approvals.ops.iter())
            .filter(|g| matches!(g.state, OpState::Held { .. }))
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
    fn overflow(&mut self) {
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
            let category = self
                .turn
                .as_ref()
                .and_then(|t| t.approvals.op(&id))
                .map(|g| g.category.clone());
            self.close_operation(
                &id,
                Refuse::Deny(TOOL_FACTS.reasons.withdrawn.clone()),
                category.map(|category| Audit {
                    kind: None,
                    category,
                    source: Source::Policy,
                    verdict: Verdict::Denied,
                    reason: Some(AuditReason::Store(Code::Cancelled)),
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
        if !approvals.questions.is_empty() || !approvals.natives.is_empty() {
            approvals.interrupted = true;
        }
        approvals.questions.clear();
        approvals.native_grants.clear();
        let natives = std::mem::take(&mut approvals.natives);
        let closing: Vec<String> = (approvals.ops.iter())
            .filter(|g| {
                matches!(
                    g.state,
                    OpState::Held { .. } | OpState::Asking { .. } | OpState::Permitted { .. }
                )
            })
            .map(|g| g.op.id().to_owned())
            .collect();
        if let Some(conn) = &conn {
            for native in natives {
                let _ = conn.resolve_permission(&native.request.key, PermissionReply::Cancelled);
            }
        }
        for id in closing {
            let audit = self
                .turn
                .as_ref()
                .and_then(|t| t.approvals.op(&id))
                .and_then(|g| {
                    matches!(g.state, OpState::Held { .. } | OpState::Asking { .. }).then(|| {
                        Audit {
                            kind: None,
                            category: g.category.clone(),
                            source: Source::Policy,
                            verdict: Verdict::Denied,
                            reason: Some(AuditReason::Store(code)),
                        }
                    })
                });
            self.close_operation(&id, Refuse::Deny(reason.to_owned()), audit);
        }
    }
}
