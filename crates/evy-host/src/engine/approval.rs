//! The approval state: every native tool call of the active turn is decided before it runs, and
//! the owner answers the questions that needs from the desktop.
//!
//! - **Checks.** A runtime's hook sends `check` with the call as the model wrote it before the
//!   tool runs. The engine derives the policy facts from what it reads on disk itself
//!   ([`super::facts`]), builds one immutable [`Operation`] with a fresh, unpredictable id,
//!   assesses it, has the local classifier score it off the loop (the check waits for the
//!   answer, the classifier's timeout or the end of the turn) and joins the two answers
//!   ([`policy::join`]), matches it against what the owner asked for in this turn (each match
//!   is consumed once), looks up saved grants and decides. Each (session, call id) is checked
//!   once per turn. An allow begins and claims the operation in the store back to back, so it
//!   is dispatched the moment it is answered; routine work with no authority to record stays
//!   in memory. A mutation's target is observed again just before that, and a changed file is
//!   denied. A deny is recorded and answered at once; a question holds the check until the
//!   owner answers, the question expires, the hook hangs up, or the turn is stopped, switched
//!   or shut down. The hook's `report` records the outcome once, even after the turn ended.
//! - **Questions.** One question per check, access before action. Approve counts once for this
//!   operation; Remember (offered only when the decision table allows remembering) stages a
//!   grant and saves it only after every check is approved and the hook reported the call.
//!   This call uses one-time prompt authority. Decline denies.
//!   A command is decided like any other call, by what it touches: it never asks for being a
//!   command. One whose text establishes nothing proceeds (Phase 1 does not isolate the shell),
//!   and the audit records that with the `unestablished_resource` reason; a scheduled turn runs
//!   none. An allowed command runs behind the launch's prefix. Questions are display data
//!   ([`ApprovalView`]); the reply handles stay here. At most the configured number wait at
//!   once: one more stops the turn and denies everything still waiting, granting nothing.
//! - **Native challenges.** A runtime may still ask through ACP about a call its hook was
//!   allowed. When the request names exactly that call (the same command as sent, or the same
//!   tool, arguments and single diff), the allow answers it. Any other native request needs its
//!   own decision, and approval selects only the allow-once option.
//! - **Lifetime.** All of this belongs to the turn. Stop, expiry, overflow, a switch's drain
//!   (questions stay answerable until the turn ends) and shutdown retire it: waiting checks are
//!   denied, native requests are answered `cancelled`, in-flight intent extraction and scoring
//!   are cancelled, and a reply that still ends normally afterwards is not committed. An
//!   accepted Stop wins over that late normal end even when nothing was waiting. Expiry and
//!   overflow end the turn with a message in its chat, scheduled turns included.
//! - **Privacy.** Arguments, previews, recipients and amounts are never logged or serialized;
//!   `Debug` shows ids and states only.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use async_trait::async_trait;
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::Core;
use super::facts::{self, Derived, Observation, PageQuery, Shown, TOOL_FACTS, ToolRule};
use super::grants::{GrantId, NewGrant, PermissionStore};
use super::intent::ollama::Failure;
use super::intent::{Candidates, IntentExtractor, OwnerInput, PageNamer, PageQuestion, Selection};
use super::operations::{
    AuditReason, Authority, Code, DispatchPermit, Event as Audit, Refusal, Source, Verdict,
};
use super::policy::{
    self, Basis, Category, Check, CheckSource, Coverage, Decision, Kind, Operation, Reason,
    Recurrence, Ruling, TaskSource, TurnContext,
};
use super::turn::TurnPhase;
use crate::acp::{PermissionOptionKind, PermissionReply, PermissionRequest, RequestKey};
use crate::api::{ApprovalKey, ApprovalView, Event, OwnerDecision, PromptSelection};
use crate::config::Component;
use crate::contracts::{PAGE_SUBJECT, PERMISSIONS, wire_name};
use crate::record::new_id;
use crate::runtime::RuntimeKind;
use crate::tools::permissions::{Caller, CheckReply, CheckRequest, ExecutorRequest};

mod view;

#[cfg(test)]
pub(super) fn force_contracts() {
    std::sync::LazyLock::force(&TEXT);
}
use view::TEXT;

pub(super) fn turn_errors() -> &'static view::TurnErrors {
    &TEXT.turn_errors
}

pub(super) fn runtime_stops() -> &'static view::RuntimeStops {
    &TEXT.runtime_stops
}

#[derive(Default)]
pub(super) enum Intent {
    /// Nothing was extracted: a scheduled turn, an input too large, or extraction failed or ran
    /// out of time. Ordinary policy decides every step.
    #[default]
    None,
    /// An interactive turn whose first native step has not arrived yet. Extraction starts with
    /// that step, when the model is no longer busy with the agent's first reply.
    Deferred(OwnerInput),
    /// Extraction runs; checks wait for it.
    Pending,
    Ready {
        input: OwnerInput,
        candidates: Candidates,
    },
}

/// A task off the loop (intent extraction, scoring) that is cancelled when this is dropped: when
/// the turn is retired, including on early exits.
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The turn's operations in the order they were checked, found by id through one index.
#[derive(Default)]
struct Ops {
    by_order: BTreeMap<u64, CheckedOp>,
    order_of: HashMap<String, u64>,
    next: u64,
}

impl Ops {
    fn push(&mut self, entry: CheckedOp) {
        self.next += 1;
        self.order_of.insert(entry.op.id().to_owned(), self.next);
        self.by_order.insert(self.next, entry);
    }

    fn get(&self, id: &str) -> Option<&CheckedOp> {
        self.by_order.get(self.order_of.get(id)?)
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut CheckedOp> {
        self.by_order.get_mut(self.order_of.get(id)?)
    }

    fn iter(&self) -> impl Iterator<Item = &CheckedOp> {
        self.by_order.values()
    }

    fn iter_mut(&mut self) -> impl Iterator<Item = &mut CheckedOp> {
        self.by_order.values_mut()
    }

    fn len(&self) -> usize {
        self.by_order.len()
    }
}

#[derive(Default)]
pub(super) struct Approvals {
    ops: Ops,
    /// Unresolved questions, oldest first.
    questions: Vec<Question>,
    pub intent: Intent,
    /// Opt-in extraction still running. Dropped on retirement, which cancels it.
    extraction: Option<AbortOnDrop>,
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
    pub(super) fn views(&self) -> Vec<ApprovalView> {
        self.questions.iter().map(|q| q.view.clone()).collect()
    }

    pub(super) fn claimed_write(
        &self,
        write: &super::write_verification::WriteVerification,
    ) -> bool {
        self.ops.iter().any(|entry| {
            matches!(
                entry.state,
                OpState::Dispatched | OpState::Questioned | OpState::Ended
            ) && write.matches(&entry.op, &entry.tool)
        })
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.questions.iter().map(|q| q.deadline).min()
    }

    /// Reply handles of checks still waiting, to notice a hook that hangs up.
    pub(super) fn waiting_replies(&mut self) -> Vec<&mut oneshot::Sender<CheckReply>> {
        (self.ops.iter_mut())
            .filter_map(|op| match &mut op.state {
                OpState::Held { reply }
                | OpState::Asking { reply, .. }
                | OpState::Committing { reply } => Some(reply),
                _ => None,
            })
            .collect()
    }

    fn ready(&self, id: &str) -> bool {
        !matches!(self.intent, Intent::Pending)
            && (self.op(id))
                .is_some_and(|entry| matches!(entry.state, OpState::Held { .. }) && !entry.waits())
    }

    fn op(&self, id: &str) -> Option<&CheckedOp> {
        self.ops.get(id)
    }

    fn op_mut(&mut self, id: &str) -> Option<&mut CheckedOp> {
        self.ops.get_mut(id)
    }

    /// The stream showed the call `tool_call_id` end: no question can use its allow any more.
    pub(super) fn ended(&mut self, tool_call_id: &str) {
        for entry in self.ops.iter_mut() {
            if entry.tool_call_id == tool_call_id && entry.state.running() {
                entry.state = OpState::Ended;
            }
        }
    }

    /// The allowed call `operation` was reported: no question can use it any more.
    pub(super) fn reported(&mut self, operation: &str) {
        if let Some(entry) = self.op_mut(operation) {
            entry.state = OpState::Reported;
        }
    }

    pub(super) fn was_reported(&self, operation: &str) -> bool {
        self.op(operation)
            .is_some_and(|entry| matches!(entry.state, OpState::Reported))
    }
}

struct CheckedOp {
    op: Operation,
    /// Set while a browser step waits for its site's subject. The page's address and title stay
    /// here, in memory only.
    naming: Option<PageQuery>,
    staged: Vec<NewGrant>,
    tool: String,
    tool_call_id: String,
    assessment: policy::Assessment,
    /// Set while the local classifier scores this operation. Dropped on retirement, which
    /// cancels it.
    scoring: Option<AbortOnDrop>,
    /// What the local classifier said, once it answered in time.
    prediction: Option<policy::Prediction>,
    shown: Shown,
    /// The file a file tool acts on, as the host read it before deciding.
    target: Option<facts::Target>,
    /// The arguments the allow overwrites: the checked absolute path, the prefixed command.
    replaced: Option<serde_json::Map<String, serde_json::Value>>,
    /// The text put before a command ([`crate::runtime::commands`]).
    prefix: Option<String>,
    /// Whether the report must carry the result (a tool whose reply lists the open pages).
    wants_result: bool,
    /// Latest answer time, shared by extraction and every sequential question.
    deadline: Instant,
    expires_at_ms: i64,
    state: OpState,
}

impl CheckedOp {
    fn waits(&self) -> bool {
        self.naming.is_some() || self.scoring.is_some()
    }
}

enum OpState {
    /// Waiting for intent extraction, or for the page's subject, before deciding.
    Held {
        reply: oneshot::Sender<CheckReply>,
    },
    Asking {
        reply: oneshot::Sender<CheckReply>,
        /// Checks still to answer, the one asked first.
        pending: VecDeque<Check>,
        authority: Vec<(Kind, Authority)>,
    },
    /// Allowed; its target is being read again before the allow is sent.
    Committing {
        reply: oneshot::Sender<CheckReply>,
    },
    /// Allowed and recorded as dispatched; running as far as EVY knows.
    Dispatched,
    /// Running, and one of the runtime's own questions about it was answered by its allow.
    Questioned,
    /// The stream showed it end; its report has not arrived.
    Ended,
    Reported,
    /// Denied or withdrawn.
    Closed,
}

impl OpState {
    /// The check's reply, while the hook waits for it.
    fn reply(&self) -> Option<&oneshot::Sender<CheckReply>> {
        match self {
            OpState::Held { reply }
            | OpState::Asking { reply, .. }
            | OpState::Committing { reply } => Some(reply),
            _ => None,
        }
    }

    fn take_reply(&mut self, next: OpState) -> Option<oneshot::Sender<CheckReply>> {
        match std::mem::replace(self, next) {
            OpState::Held { reply }
            | OpState::Asking { reply, .. }
            | OpState::Committing { reply } => Some(reply),
            _ => None,
        }
    }

    /// Allowed, not reported, and not seen ending.
    fn running(&self) -> bool {
        matches!(self, OpState::Dispatched | OpState::Questioned)
    }
}

enum Asks {
    Check {
        op: String,
        check: Check,
    },
    /// An independent ACP request. Its option IDs never confer a check's authority.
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

/// Whether a runtime question about an edit of `tool` with `arguments` and `diff` names `entry`:
/// the checked tool, arguments and path, replacing the text EVY read.
fn edit_asked_about(
    entry: &CheckedOp,
    tool: &str,
    arguments: &serde_json::Value,
    diff: &crate::acp::NativeDiff,
) -> bool {
    let Some(target) = &entry.target else {
        return false;
    };
    let mut checked = entry.op.parameters().clone();
    if let (Some(fields), Some(replaced)) = (checked.as_object_mut(), &entry.replaced) {
        fields.extend(replaced.clone());
    }
    let baseline = match (&target.version, &diff.old_text) {
        (Some(facts::Version::Sha256(sha)), Some(old)) => {
            crate::runtime::install::sha256_hex(old.as_bytes()) == *sha
        }
        (Some(facts::Version::Missing), None) => true,
        _ => false,
    };
    entry.tool == tool && checked == *arguments && diff.path == target.path && baseline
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

/// The arguments an allow overwrites, and the prefix a command got.
type Replacement = (
    Option<serde_json::Map<String, serde_json::Value>>,
    Option<String>,
);

enum Exposure {
    /// A tool of EVY's own MCP server.
    Own,
    /// A tool of a group this launch turned on.
    On,
    Off,
}

impl Audit {
    fn decided(category: Category, source: Source, verdict: Verdict, reason: AuditReason) -> Audit {
        Audit {
            kind: None,
            category,
            source,
            verdict,
            reason: Some(reason),
            check: None,
        }
    }

    fn prompted(check: &Check, verdict: Verdict) -> Audit {
        Audit {
            kind: Some(check.kind),
            category: check.category.clone(),
            source: Source::Prompt,
            verdict,
            reason: Some(AuditReason::Policy(check.reason)),
            check: Some(check.source),
        }
    }
}

/// An extractor answering from a script, for tests (see `EngineParts::with_intent_script`).
pub(super) struct Scripted(pub super::IntentScript);

#[async_trait]
impl IntentExtractor for Scripted {
    async fn extract(&self, input: OwnerInput) -> Result<Candidates, Failure> {
        let json = (self.0)(&input.text).await.ok_or(Failure::Unreachable)?;
        Candidates::parse(&json).map_err(|_invalid| Failure::InvalidReply)
    }
}

/// A page namer answering from a script, for tests (see `EngineParts::with_page_script`).
pub(super) struct ScriptedPages(pub super::PageScript);

#[async_trait]
impl PageNamer for ScriptedPages {
    async fn name(&self, page: PageQuestion) -> Result<String, Failure> {
        (self.0)(&page.address, page.title.as_deref())
            .await
            .ok_or(Failure::Unreachable)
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

/// Recover before publishing the store to the engine or its history reader.
/// On failure ordinary work continues and protected steps pause.
pub(super) fn open_permissions(
    config: &crate::config::HostConfig,
    log: &crate::api::LogSink,
    now_ms: i64,
) -> Option<PermissionStore> {
    let settings = &config.settings.engine().permissions;
    let store = PermissionStore::open(&config.layout(), settings)
        .inspect_err(|e| {
            log.error(
                Component::Engine,
                format!("opening permissions failed, protected steps pause: {e}"),
            );
        })
        .ok()?;
    let recovered = store
        .recover(now_ms)
        .inspect_err(|e| {
            log.error(
                Component::Engine,
                format!("recovering permissions failed, protected steps pause: {e}"),
            );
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

    fn audit(&self, op: &Operation, event: &Audit) {
        if let Some(store) = self.store()
            && let Err(e) = store.record_decision(op, event, self.clock.now_ms())
        {
            self.log.warn(
                Component::Engine,
                format!("recording a permission decision for {}: {e}", op.id()),
            );
        }
    }

    pub(super) fn refresh_grants(&mut self) -> bool {
        let owner = self.owner();
        let views = self
            .store()
            .map(|store| store.views(&owner, &self.host_id, self.clock.now_ms()));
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

    pub(super) fn on_permission(&mut self, request: ExecutorRequest) {
        match request {
            ExecutorRequest::Attach {
                caller,
                session_id,
                reply,
            } => self.on_attach(caller, &session_id, reply),
            ExecutorRequest::Check {
                caller,
                generation,
                deadline,
                request,
                observed,
                reply,
            } => self.on_check(caller, generation, deadline, request, &observed, reply),
            ExecutorRequest::Report {
                caller,
                request,
                reply,
            } => self.on_report(caller, &request, reply),
        }
    }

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

    fn on_check(
        &mut self,
        caller: Caller,
        generation: u64,
        deadline: Instant,
        request: CheckRequest,
        observed: &Observation,
        reply: oneshot::Sender<CheckReply>,
    ) {
        let deadline = deadline - self.config.settings.engine().approvals.reply_margin;
        let reasons = &TOOL_FACTS.reasons;
        let deny = |reply: oneshot::Sender<CheckReply>, reason: &str| {
            let _ = reply.send(CheckReply::denied(reason));
        };
        if reply.is_closed() {
            return;
        }
        if !self.hook_is(caller) {
            return deny(reply, &reasons.no_active_turn);
        }
        if deadline <= self.clock.now() {
            return deny(reply, &reasons.expired);
        }
        let runtime = caller.runtime;
        let Some(context) = self.live_context(runtime, generation, &request.session_id) else {
            let other_session = (self.turn.as_ref()).is_some_and(|turn| {
                matches!(&turn.phase, TurnPhase::Streaming { session_id, .. }
                    if *session_id != request.session_id)
            });
            let reason = if other_session {
                &reasons.unknown_session
            } else {
                &reasons.no_active_turn
            };
            return deny(reply, reason);
        };
        // Each call id is checked once in a turn, whatever was answered (review 2).
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let fresh = turn.calls.check(&request.tool_call_id) && !request.tool_call_id.is_empty();
        if !fresh {
            return deny(reply, &reasons.repeated_call);
        }
        match self.exposure(runtime, &request.tool) {
            Exposure::Own => return self.allow_own(caller, &request, reply),
            Exposure::Off => return deny(reply, &reasons.not_enabled),
            Exposure::On => {}
        }
        let paths = self.path_context(runtime);
        let no_pages = facts::Pages::default();
        let pages = self.session_pages(&request.session_id).unwrap_or(&no_pages);
        let Derived {
            facts,
            shown,
            query: naming,
            target,
            refusal,
        } = facts::derive(
            &paths,
            &request.tool,
            &request.arguments,
            observed,
            pages,
            &self.page_subjects,
        );
        if let Some(reason) = refusal {
            return deny(reply, &reason);
        }
        let rule = TOOL_FACTS.rule(runtime, &request.tool);
        let Some((replaced, prefix)) = self.replacement(rule, &request.arguments, target.as_ref())
        else {
            // A command that cannot carry the owner's environment and the mark does not run.
            return deny(reply, &crate::contracts::PREFLIGHT.reasons.unavailable);
        };
        // A listing teaches the open pages; any browser step's failure may say the server
        // cannot reach the browser yet.
        let wants_result = matches!(rule, Some(ToolRule::Browser { .. }));
        let outside = target.as_ref().is_some_and(|target| target.outside);
        let op = match Operation::new(new_id(), context, facts, request.arguments) {
            Ok(op) => op.located_outside(outside),
            Err(e) => {
                self.log.warn(
                    Component::Engine,
                    format!("{} from {runtime} refused: {e:#}", request.tool),
                );
                return deny(reply, &reasons.unknown_operation);
            }
        };
        let assessment = policy::assess(&op);
        let id = op.id().to_owned();
        let scoring = self.start_scoring(&op, runtime, &request.tool, generation);
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        turn.approvals.ops.push(CheckedOp {
            assessment,
            scoring,
            prediction: None,
            op,
            naming,
            staged: Vec::new(),
            tool: request.tool,
            tool_call_id: request.tool_call_id,
            shown,
            target,
            replaced,
            prefix,
            wants_result,
            deadline,
            expires_at_ms: self.clock.now_ms()
                + deadline
                    .saturating_duration_since(self.clock.now())
                    .as_millis() as i64,
            state: OpState::Held { reply },
        });
        if matches!(turn.approvals.intent, Intent::Deferred(_)) {
            self.begin_intent();
        }
        self.start_naming();
        self.decide_if_ready(&id);
    }

    /// Whether `tool` is one of EVY's own, one the launch turned on, or neither.
    fn exposure(&self, runtime: RuntimeKind, tool: &str) -> Exposure {
        let own: Vec<String> = (crate::contracts::MCP.tools.iter())
            .map(|tool| tool.name.clone())
            .collect();
        if TOOL_FACTS.is_own_tool(tool, &crate::contracts::MCP.server_name, &own) {
            return Exposure::Own;
        }
        let groups = self.config.settings.native_tools(runtime);
        if crate::runtime::policy::tools(runtime, groups).contains(&tool.to_owned()) {
            Exposure::On
        } else {
            Exposure::Off
        }
    }

    /// The arguments an allow overwrites and the prefix a command gets: `None` when a command
    /// cannot carry them.
    fn replacement(
        &self,
        rule: Option<&ToolRule>,
        arguments: &serde_json::Value,
        target: Option<&facts::Target>,
    ) -> Option<Replacement> {
        match (rule, target) {
            (Some(ToolRule::File { path, .. }), Some(target)) => {
                let replaced = serde_json::Map::from_iter([(
                    path.clone(),
                    serde_json::Value::String(target.path.clone()),
                )]);
                Some((Some(replaced), None))
            }
            (Some(ToolRule::Shell { command, .. }), _) => {
                let text = arguments.get(command).and_then(serde_json::Value::as_str)?;
                let commands = self.hook.as_ref()?.commands.as_ref()?;
                let prefix = crate::runtime::commands::prefix(commands)?;
                let replaced = serde_json::Map::from_iter([(
                    command.clone(),
                    serde_json::Value::String(crate::runtime::commands::prefixed(&prefix, text)),
                )]);
                Some((Some(replaced), Some(prefix)))
            }
            _ => Some((None, None)),
        }
    }

    fn decide_if_ready(&mut self, id: &str) {
        if (self.turn.as_ref()).is_some_and(|t| t.approvals.ready(id)) {
            self.decide_operation(id);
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
            .filter_map(|entry| entry.naming.clone())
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
                        Ok(Err(failure)) => Err(wire_name(&failure)),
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
    pub(super) fn on_page_subject(&mut self, site: &str, result: Result<String, String>) {
        self.naming.remove(site);
        let result = result.and_then(|subject| {
            (PAGE_SUBJECT.subjects().contains(&subject))
                .then_some(subject)
                .ok_or_else(|| wire_name(&Failure::InvalidReply))
        });
        let subject = match result {
            Ok(subject) => {
                self.page_subjects.insert(site.to_owned(), subject.clone());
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
        for entry in turn.approvals.ops.iter_mut() {
            if (entry.naming.as_ref()).is_none_or(|query| query.site != site) {
                continue;
            }
            entry.naming = None;
            let id = entry.op.id().to_owned();
            // The same id, turn and arguments: only the page's nature is new, and the digest
            // binds the new facts.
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

    /// Commands can arrive in the same tick as a disconnect. Recheck before
    /// publishing another question or saving the answer.
    fn check_waiting(&mut self, id: &str) -> bool {
        let Some(entry) = self.turn.as_ref().and_then(|t| t.approvals.op(id)) else {
            return false;
        };
        let Some(reply) = entry.state.reply() else {
            return false;
        };
        if reply.is_closed() {
            self.on_check_left();
            return false;
        }
        if entry.deadline <= self.clock.now() {
            self.close_operation(id, &TOOL_FACTS.reasons.expired, None);
            return false;
        }
        true
    }

    fn decide_operation(&mut self, id: &str) {
        if !self.check_waiting(id) {
            return;
        }
        let owner = self.owner();
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        let approvals = &turn.approvals;
        let Some(entry) = approvals.op(id) else {
            return;
        };
        let op = &entry.op;
        let coverage = match &approvals.intent {
            Intent::Ready { input, candidates } => {
                policy::match_intent(candidates, input, op, &approvals.consumed)
            }
            _ => Coverage::none(op),
        };
        let saved = self
            .store()
            .map(|s| s.list(&owner, &self.host_id, self.clock.now_ms()));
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
        let category = entry.assessment.category.clone();
        let unestablished = facts::unestablished(op);
        let joined = policy::join(&entry.assessment, entry.prediction.as_ref());
        if joined.added() {
            self.log.info(
                Component::Engine,
                format!("the local permission model adds a check to operation {id}"),
            );
        }
        let ruling = policy::decide_check(op, &joined, &coverage, &grants);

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
                    &wire_name(&reason),
                    Some(Audit::decided(
                        category,
                        source,
                        Verdict::Denied,
                        AuditReason::Policy(reason),
                    )),
                );
            }
            Decision::Pause(reason) => self.close_operation(
                id,
                &wire_name(&reason),
                Some(Audit::decided(
                    category,
                    Source::Policy,
                    Verdict::Denied,
                    AuditReason::Policy(reason),
                )),
            ),
            Decision::Proceed => {
                if unestablished
                    && let Some(entry) = self.turn.as_ref().and_then(|t| t.approvals.op(id))
                {
                    self.audit(
                        &entry.op,
                        &Audit::decided(
                            category,
                            Source::Policy,
                            Verdict::Allowed,
                            AuditReason::Policy(Reason::UnestablishedResource),
                        ),
                    );
                }
                self.begin_operation(id, &authority, store_ok);
            }
            Decision::Ask(_) if !store_ok => {
                self.close_operation(id, &TOOL_FACTS.reasons.store_unavailable, None);
            }
            Decision::Ask(checks) => self.ask_operation(id, checks, authority),
        }
    }

    fn ask_operation(&mut self, id: &str, checks: Vec<Check>, authority: Vec<(Kind, Authority)>) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let approvals = &mut turn.approvals;
        let Some(entry) = approvals.ops.get_mut(id) else {
            return;
        };
        let OpState::Held { reply } = std::mem::replace(&mut entry.state, OpState::Closed) else {
            return;
        };
        entry.state = OpState::Asking {
            reply,
            pending: checks.into(),
            authority,
        };
        self.ask_next(id);
    }

    fn close_operation(&mut self, id: &str, reason: &str, audit: Option<Audit>) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let Some(entry) = turn.approvals.op_mut(id) else {
            return;
        };
        if let Some(write) = &mut turn.write_verification
            && reason == TOOL_FACTS.reasons.declined
            && write.matches(&entry.op, &entry.tool)
        {
            write.declined = true;
        }
        entry.scoring = None;
        if let Some(reply) = entry.state.take_reply(OpState::Closed) {
            let _ = reply.send(CheckReply::denied(reason));
        }
        if let Some(audit) = audit
            && let Some(entry) = self.turn.as_ref().and_then(|t| t.approvals.op(id))
        {
            self.audit(&entry.op, &audit);
        }
        self.drop_questions_of(id);
    }

    /// Let `id` run on `authority`. A change to a file resolves its checked path again first,
    /// off the loop and within `tools.observe_wait`: unless it finds the same target in that
    /// time, nothing is dispatched (review 4).
    fn begin_operation(&mut self, id: &str, authority: &[(Kind, Authority)], store_ok: bool) {
        let committing = (self.turn.as_ref().and_then(|t| t.approvals.op(id)))
            .is_some_and(|entry| matches!(entry.state, OpState::Committing { .. }));
        if committing || !self.check_waiting(id) {
            return;
        }
        let Some(runtime) = self.turn.as_ref().map(|turn| turn.runtime) else {
            return;
        };
        let paths = self.path_context(runtime);
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let generation = turn.generation;
        let Some(entry) = turn.approvals.op_mut(id) else {
            return;
        };
        let Some(target) = entry.target.clone().filter(|t| t.version.is_some()) else {
            return self.commit_operation(id, authority, store_ok);
        };
        if let Some(reply) = entry.state.take_reply(OpState::Closed) {
            entry.state = OpState::Committing { reply };
        }
        self.drop_questions_of(id);
        let operation = id.to_owned();
        let authority = authority.to_vec();
        let (failed, failed_authority) = (operation.clone(), authority.clone());
        let wait = self.config.settings.tools().observe_wait;
        self.spawn_task(
            async move {
                let read = tokio::task::spawn_blocking(move || facts::reobserve(&target, &paths));
                let unchanged = matches!(tokio::time::timeout(wait, read).await, Ok(Ok(true)));
                super::TaskMsg::Reobserved {
                    generation,
                    operation,
                    unchanged,
                    authority,
                    store_ok,
                }
            },
            move |_| super::TaskMsg::Reobserved {
                generation,
                operation: failed,
                unchanged: false,
                authority: failed_authority,
                store_ok,
            },
        );
    }

    /// The target of `operation` was read again: commit it if nothing changed and the call is
    /// still the turn's, on the same connection, and still waiting.
    pub(super) fn on_reobserved(
        &mut self,
        generation: u64,
        operation: &str,
        unchanged: bool,
        authority: &[(Kind, Authority)],
        store_ok: bool,
    ) {
        let connection = self.running().map(|r| r.conn.id());
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let current = turn.generation == generation && !turn.cancelling;
        let committing = |g: &&mut CheckedOp| matches!(g.state, OpState::Committing { .. });
        let Some(entry) = turn.approvals.op_mut(operation).filter(committing) else {
            return;
        };
        if !current || Some(entry.op.context().connection) != connection {
            return self.close_operation(operation, &TOOL_FACTS.reasons.cancelled, None);
        }
        if !unchanged {
            return self.close_operation(operation, &TOOL_FACTS.reasons.changed, None);
        }
        self.commit_operation(operation, authority, store_ok);
    }

    /// Record `id` as checked and dispatched on `authority` in back-to-back store transactions,
    /// then allow it once under a fresh key.
    ///
    /// Grants staged by Remember are saved only when the hook reports the call, which proves it
    /// received the allow. A refusal, a store failure or a lost allow saves nothing; a lost
    /// allow leaves the operation dispatched, so it ends unknown.
    fn commit_operation(&mut self, id: &str, authority: &[(Kind, Authority)], store_ok: bool) {
        if !self.check_waiting(id) {
            return;
        }
        let reasons = &TOOL_FACTS.reasons;
        let Some(entry) = self.turn.as_ref().and_then(|t| t.approvals.op(id)) else {
            return;
        };
        let joined = policy::join(&entry.assessment, entry.prediction.as_ref());
        let checks: Vec<(Kind, CheckSource)> = (authority.iter())
            .filter_map(|(kind, _)| joined.source(*kind).map(|source| (*kind, source)))
            .collect();
        let now_ms = self.clock.now_ms();
        let begun = match self.store() {
            Some(store) if store_ok => Some(
                store
                    .begin_checked(
                        &entry.op,
                        &entry.assessment.category,
                        authority,
                        &checks,
                        store.policy_version(),
                        now_ms,
                    )
                    .and_then(|_| store.claim_dispatch(id, entry.op.digest(), now_ms)),
            ),
            _ => None,
        };
        let permit = match begun {
            Some(Ok(permit)) => Some(permit),
            Some(Err(refusal)) => {
                // The operation may have been recorded as pending: it never runs.
                if let Some(store) = self.store()
                    && let Err(e) = store.cancel(id, now_ms)
                {
                    self.log.warn(Component::Engine, format!("{e}"));
                }
                let reason = match refusal {
                    Refusal::Refused(code) => wire_name(&code),
                    Refusal::Unavailable(e) => {
                        self.log.warn(Component::Engine, format!("{e}"));
                        if authority.is_empty() {
                            return self.close_operation(id, &reasons.store_unavailable, None);
                        }
                        reasons.store_unavailable.clone()
                    }
                };
                return self.close_operation(id, &reason, None);
            }
            None => None,
        };
        if permit.is_none() && !authority.is_empty() {
            // Protected work needs a durable record of its authority.
            self.close_operation(id, &reasons.store_unavailable, None);
            return;
        }
        self.dispatch(id, permit.as_ref());
    }

    /// Answer `id`'s waiting check with an allow under a fresh, unpredictable key.
    /// Without a `permit` the operation is known in memory only.
    fn dispatch(&mut self, id: &str, permit: Option<&DispatchPermit>) {
        let key = uuid::Uuid::new_v4().simple().to_string();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let write = (turn.write_verification.as_ref()).and_then(|write| {
            let entry = turn.approvals.op(id)?;
            write
                .matches(&entry.op, &entry.tool)
                .then(|| super::hooks::written(&entry.op, &entry.tool, entry.target.as_ref()))?
        });
        let Some(entry) = turn.approvals.op_mut(id) else {
            return;
        };
        let reply = entry.state.take_reply(OpState::Dispatched);
        turn.calls.allow(&entry.tool_call_id);
        if let (Some(prefix), Some((field, sent)), super::Runtime::Running(running)) = (
            entry.prefix.as_deref(),
            (entry.replaced.as_ref()).and_then(|replaced| replaced.iter().next()),
            &self.runtime,
        ) && let Some(sent) = sent.as_str()
        {
            let command = crate::runtime::commands::shown(sent, prefix);
            running
                .conn
                .issued_prefix(&entry.tool_call_id, field, prefix, command);
        }
        let order = self.hook.as_mut().map_or(0, |hook| {
            hook.dispatches += 1;
            hook.dispatches
        });
        let allow = CheckReply::Allow {
            operation: key.clone(),
            arguments: entry.replaced.clone(),
            result: entry.wants_result,
        };
        let dispatched = super::hooks::Dispatched {
            operation: permit
                .map_or(id, DispatchPermit::idempotency_key)
                .to_owned(),
            generation: turn.generation,
            connection: entry.op.context().connection,
            session: entry.op.context().session.clone(),
            runtime: entry.op.runtime(),
            order,
            tool: entry.tool.clone(),
            parameters: matches!(
                TOOL_FACTS.rule(entry.op.runtime(), &entry.tool),
                Some(ToolRule::Browser { .. })
            )
            .then(|| entry.op.parameters().clone()),
            recorded: permit.is_some(),
            staged: std::mem::take(&mut entry.staged),
            write,
        };
        self.drop_questions_of(id);
        self.await_report(key, dispatched);
        if let Some(reply) = reply
            && reply.send(allow).is_err()
        {
            // The hook left after the dispatch was recorded: the call may still run, so it
            // stays dispatched and ends unknown if no report comes.
            self.log.info(
                Component::Engine,
                format!("operation {id} was allowed after its hook stopped waiting"),
            );
        }
    }

    /// One of EVY's own tools: it runs under its own MCP rules, so nothing is recorded here.
    /// The call is remembered, so the stream does not take it for an unchecked one.
    fn allow_own(
        &mut self,
        caller: Caller,
        request: &CheckRequest,
        reply: oneshot::Sender<CheckReply>,
    ) {
        let key = uuid::Uuid::new_v4().simple().to_string();
        if let Some(turn) = self.turn.as_mut() {
            turn.calls.allow(&request.tool_call_id);
        }
        if let Some(hook) = self.hook.as_mut().filter(|h| h.launch == caller.launch) {
            hook.own.insert(key.clone());
        }
        let _ = reply.send(CheckReply::Allow {
            operation: key,
            arguments: None,
            result: false,
        });
    }

    /// A report proves the runtime received the allow for this exact operation.
    pub(super) fn save_staged(&mut self, staged: &[NewGrant]) {
        if staged.is_empty() {
            return;
        }
        let Some(store) = self.store() else {
            return;
        };
        if let Err(e) = store.remember(staged, self.clock.now_ms()) {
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

    fn ask_next(&mut self, id: &str) {
        if !self.check_waiting(id) {
            return;
        }
        let max = self.config.settings.engine().approvals.limits.max_pending;
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        let Some(entry) = turn.approvals.op(id) else {
            return;
        };
        let OpState::Asking { pending, .. } = &entry.state else {
            return;
        };
        let Some(check) = pending.front().cloned() else {
            return;
        };
        if turn.approvals.questions.len() >= max {
            self.overflow();
            return;
        }
        let deadline = entry.deadline;
        let view = self.check_view(turn, entry, &check, ApprovalKey(new_id()));
        self.audit(&entry.op, &Audit::prompted(&check, Verdict::Requested));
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
        if let Some(option) = allow_once(&request)
            && let Some(id) = self.allowed_call_asked_about(&request)
        {
            if let Some(entry) = self.turn.as_mut().and_then(|t| t.approvals.op_mut(&id)) {
                entry.state = OpState::Questioned;
            }
            return answer(PermissionReply::Selected(option));
        }
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        if turn.approvals.questions.len() >= max {
            answer(PermissionReply::Cancelled);
            self.overflow();
            return;
        }
        let deadline = self.clock.now() + self.approval_timeout();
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

    /// The call this runtime question is about, when EVY allowed exactly it in this session and
    /// turn, it is still running and no question used it yet (audit 5, reviews 4 and 9). Every
    /// call still running counts, questioned or not, so the question binds only when it can name
    /// no other: a command must be the only command running and read exactly as EVY sent it; an
    /// edit must be the only running call with the checked tool, arguments and path that replaces
    /// the text EVY read. Anything else is the owner's question.
    fn allowed_call_asked_about(&self, request: &PermissionRequest) -> Option<String> {
        let connection = self.running()?.conn.id();
        let turn = self.turn.as_ref()?;
        let words = &TOOL_FACTS.native_questions;
        let raw = request.raw_input.as_ref()?;
        let running = (turn.approvals.ops.iter()).filter(|entry| {
            entry.state.running()
                && entry.op.context().connection == connection
                && entry.op.context().session == request.session_id
        });
        let candidates: Vec<&CheckedOp> =
            if let Some(command) = raw.get(&words.command).and_then(serde_json::Value::as_str) {
                let commands: Vec<&CheckedOp> = running
                    .filter(|entry| entry.op.facts().route == policy::Route::Shell)
                    .collect();
                let [only] = commands.as_slice() else {
                    return None;
                };
                let sent = only.replaced.as_ref()?.values().next()?.as_str()?;
                commands.into_iter().filter(|_| sent == command).collect()
            } else {
                let tool = raw.get(&words.tool)?.as_str()?;
                let arguments = raw.get(&words.arguments)?;
                let [diff] = request.diffs.as_slice() else {
                    return None;
                };
                running
                    .filter(|entry| edit_asked_about(entry, tool, arguments, diff))
                    .collect()
            };
        let [only] = candidates.as_slice() else {
            return None;
        };
        matches!(only.state, OpState::Dispatched).then(|| only.op.id().to_owned())
    }

    pub(super) fn on_native_withdrawn(&mut self, key: &RequestKey) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let approvals = &mut turn.approvals;
        if let Some(index) = approvals
            .questions
            .iter()
            .position(|q| matches!(&q.asks, Asks::Native { key: k, .. } if k == key))
        {
            approvals.questions.remove(index);
            approvals.interrupted = true;
        }
    }

    pub(super) fn resolve_permission(&mut self, key: &ApprovalKey, decision: OwnerDecision) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let approvals = &mut turn.approvals;
        let Some(at) = approvals
            .questions
            .iter()
            .position(|q| q.view.request == *key)
        else {
            return;
        };
        if !approvals.questions[at]
            .view
            .choices
            .iter()
            .any(|c| c.decision == decision)
        {
            return;
        }
        let question = approvals.questions.remove(at);
        match question.asks {
            Asks::Check { op, check } => {
                self.answer_check(&op, &check, decision, question.view.expires_at_ms);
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

    fn answer_check(&mut self, id: &str, check: &Check, decision: OwnerDecision, expires: i64) {
        if !self.check_waiting(id) {
            return;
        }
        let reasons = &TOOL_FACTS.reasons;
        if decision == OwnerDecision::Decline {
            self.close_operation(
                id,
                &reasons.declined,
                Some(Audit::prompted(check, Verdict::Denied)),
            );
            return;
        }
        // Prompt authority is one-time for this call. A remembered grant stays staged until the
        // whole operation is approved and the hook reported it.
        let remembered = if decision == OwnerDecision::Remember && check.remember {
            let owner = self.owner();
            let host = self.host_id.clone();
            self.turn
                .as_ref()
                .and_then(|t| t.approvals.op(id))
                .map(|entry| {
                    let op = &entry.op;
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
            let Some(entry) = self.turn.as_mut().and_then(|t| t.approvals.op_mut(id)) else {
                return;
            };
            let OpState::Asking {
                pending, authority, ..
            } = &mut entry.state
            else {
                return;
            };
            if let Some(grant) = remembered {
                entry.staged.push(grant);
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
            Some(authority) => self.begin_operation(id, &authority, self.store().is_some()),
            None => self.ask_next(id),
        }
    }

    pub(super) fn revoke_grant(&mut self, grant: String) {
        use crate::api::RevokeOutcome;
        let write = self.store().ok_or(()).and_then(|store| {
            store
                .revoke(&GrantId::from(grant.clone()), self.clock.now_ms())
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
                let library_dir = (self.config.classifier_library.clone())
                    .unwrap_or_else(|| settings.library_dir(&self.config.data_dir));
                self.snap.classifier = ClassifierStatus::Starting;
                self.spawn_task(
                    async move {
                        let loaded = tokio::task::spawn_blocking(move || {
                            super::classifier::start(&settings, &library_dir)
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
    ) -> Option<AbortOnDrop> {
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
        if let Some(projected) = &self.hooks.projected {
            let _ = projected.send(super::Projected {
                operation: op.id().to_owned(),
                runtime,
                tool: tool.to_owned(),
                features: vector.clone(),
            });
        }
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
        Some(AbortOnDrop(task))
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
        let Some(entry) = turn.approvals.op_mut(id) else {
            return;
        };
        if entry.scoring.take().is_none() || !matches!(entry.state, OpState::Held { .. }) {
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
        let ids: Vec<String> = (turn.approvals.ops.iter())
            .map(|g| g.op.id().to_owned())
            .collect();
        for id in ids {
            self.decide_if_ready(&id);
        }
    }

    pub(super) fn overflow(&mut self) {
        self.log.warn(
            Component::Engine,
            "too many permission questions at once; stopping the turn",
        );
        self.stop_over_questions(
            &TEXT.turn_errors.too_many_questions,
            &TOOL_FACTS.reasons.too_many_questions,
            Code::Cancelled,
        );
    }

    pub(super) fn expire_approvals(&mut self) {
        let now = self.clock.now();
        let expired = self
            .turn
            .as_ref()
            .and_then(|t| t.approvals.deadline())
            .is_some_and(|deadline| deadline <= now);
        if !expired {
            return;
        }
        self.log.info(
            Component::Engine,
            "a permission question was not answered in time; stopping the turn",
        );
        self.stop_over_questions(
            &TEXT.turn_errors.expired,
            &TOOL_FACTS.reasons.expired,
            Code::AuthorityExpired,
        );
    }

    fn stop_over_questions(&mut self, error: &str, reason: &str, code: Code) {
        if let Some(turn) = self.turn.as_mut() {
            turn.approvals.interrupted = true;
            turn.approvals
                .end_error
                .get_or_insert_with(|| error.to_owned());
        }
        self.retire_approvals(reason, code);
        self.cancel_turn();
    }

    pub(super) fn on_check_left(&mut self) {
        let left: Vec<String> = self.turn.as_ref().map_or_default(|turn| {
            (turn.approvals.ops.iter())
                .filter(|g| g.state.reply().is_some_and(oneshot::Sender::is_closed))
                .map(|g| g.op.id().to_owned())
                .collect()
        });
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
                &TOOL_FACTS.reasons.withdrawn,
                category.map(|category| {
                    Audit::decided(
                        category,
                        Source::Policy,
                        Verdict::Denied,
                        AuditReason::Store(Code::Cancelled),
                    )
                }),
            );
        }
    }

    /// Stop issuing grants: every waiting check is denied and every native request answered
    /// `cancelled`. Called when the turn is cancelled or ends.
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
        for entry in approvals.ops.iter_mut() {
            entry.scoring = None;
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
            .filter(|g| g.state.reply().is_some())
            .map(|g| g.op.id().to_owned())
            .collect();
        for id in closing {
            let audit = self
                .turn
                .as_ref()
                .and_then(|t| t.approvals.op(&id))
                .and_then(|g| {
                    g.state.reply().is_some().then(|| {
                        Audit::decided(
                            g.assessment.category.clone(),
                            Source::Policy,
                            Verdict::Denied,
                            AuditReason::Store(code),
                        )
                    })
                });
            self.close_operation(&id, reason, audit);
        }
    }
}
