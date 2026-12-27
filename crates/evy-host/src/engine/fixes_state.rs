//! What EVY can do for a part that does not work, and how far it is with it. [`super::fixes`] does it.
//!
//! Each [`Fix`] is one message in a chat, for the parts that failed together. A part goes through its
//! list of `config/parts.json` once. What a fix still has to know after a restart is its [`Saved`], in the
//! row beside its message; how the part itself is, is always read from its checks.

use std::fmt::Debug;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context as _, Result};
use async_trait::async_trait;
use evy_contracts::fill;
use evy_contracts::messages::HoldReason;
use evy_contracts::parts::{FixKind, KindText, PartId, REPAIR_TEXT};
use evy_contracts::runtime_names::RuntimeKind;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::config::operational::FixSettings;
use crate::config::parts;
use crate::deps::command::Left;
use crate::deps::progress::ProgressSink;

/// What does one kind of fix for one part.
#[derive(Clone, Debug)]
pub enum FixHandler {
    /// Nothing: the list ends.
    TellMe,
    /// Installs the agent in use again, which this EVY installed.
    Reinstall,
    /// Puts back what the agent in use ran from before an update that is not judged yet.
    PutBack,
    /// Has the other agent stand in for the one in use.
    OtherAgent,
    /// Has the dependency manager install this tool of `config/dependencies.json`, in its queue.
    Tool(String),
    Work(Arc<dyn FixWork>),
}

/// Whether a fix can help now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Applies {
    Yes,
    /// Not this one, for this reason: the next in the list may.
    Skip(String),
    /// Nothing can: the list ends. The reason is a sentence without its full stop.
    TellMe(String),
}

/// A fix that is made off the engine's loop. It is dropped where it is when I press Stop.
#[async_trait]
pub trait FixWork: Debug + Send + Sync {
    /// Only looks. It must not wait.
    fn applies(&self) -> Applies;

    /// Makes it, once. The check of the part says whether it helped. A step it reports shows that it goes
    /// on.
    async fn run(&self, progress: ProgressSink) -> std::result::Result<(), FixFailed>;

    /// What it started and could not end when it was dropped, as I would find it.
    fn still_running(&self) -> Vec<String> {
        Vec::new()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FixFailed {
    /// Without the part's name.
    pub reason: String,
    /// It waits for me, or for the network.
    pub held: Option<HoldReason>,
}

/// What a tool needs that is no part of EVY: only a task that uses the tool waits for it.
#[async_trait]
pub trait ToolNeed: Debug + Send + Sync {
    /// Why the tool cannot work now, in a sentence without its full stop. It must not wait.
    fn missing(&self) -> Option<String>;

    /// Judges the fix. The error goes on from the name of what is needed.
    async fn check(&self) -> std::result::Result<(), String>;
}

/// The fix that a call of `tool` asks for.
#[derive(Clone, Debug)]
pub struct Need {
    /// As a runtime's hook names it.
    pub tool: String,
    /// What is needed, in a sentence.
    pub name: String,
    pub kind: FixKind,
    pub handler: FixHandler,
    pub need: Arc<dyn ToolNeed>,
}

/// What each fix of the lists does.
pub(super) struct Handlers {
    of_parts: Vec<(PartId, FixKind, FixHandler)>,
    needs: Vec<Need>,
}

impl Handlers {
    pub(super) fn new() -> Handlers {
        let mut handlers = Handlers {
            of_parts: Vec::new(),
            needs: Vec::new(),
        };
        for part in PartId::ALL {
            handlers.register(part, FixKind::TellMe, FixHandler::TellMe);
        }
        for kind in RuntimeKind::ALL {
            let part = PartId::agent(kind);
            handlers.register(part, FixKind::Reinstall, FixHandler::Reinstall);
            handlers.register(part, FixKind::PutBack, FixHandler::PutBack);
            handlers.register(part, FixKind::OtherAgent, FixHandler::OtherAgent);
        }
        handlers
    }

    /// Nothing but telling me is done for `parts` any more.
    pub(super) fn forget(&mut self, parts: &[PartId]) {
        self.of_parts
            .retain(|(of, does, _)| !parts.contains(of) || *does == FixKind::TellMe);
    }

    /// `handler` makes the fixes of `kind` for `part` from now on.
    pub(super) fn register(&mut self, part: PartId, kind: FixKind, handler: FixHandler) {
        self.of_parts
            .retain(|(of, does, _)| (*of, *does) != (part, kind));
        self.of_parts.push((part, kind, handler));
    }

    /// A call of the tool of `need` asks for its fix from now on, while it is missing.
    pub(super) fn register_need(&mut self, need: Need) {
        self.needs.push(need);
    }

    pub(super) fn need(&self, tool: &str) -> Option<&Need> {
        self.needs.iter().find(|need| need.tool == tool)
    }

    /// What needs `held`, by its own name or for its fix.
    pub(super) fn need_of(&self, held: &str) -> Option<Target> {
        let its = |need: &&Need| {
            need.tool == held || matches!(&need.handler, FixHandler::Tool(tool) if tool == held)
        };
        let need = self.needs.iter().find(its)?;
        Some(Target::Tool(need.tool.clone()))
    }

    pub(super) fn of(&self, target: &Target, kind: FixKind) -> Option<FixHandler> {
        match target {
            Target::Part(part) => (self.of_parts.iter())
                .find(|(of, does, _)| (of, *does) == (part, kind))
                .map(|(_, _, handler)| handler.clone()),
            Target::Tool(tool) if kind != FixKind::TellMe => {
                self.need(tool).map(|need| need.handler.clone())
            }
            Target::Tool(_) | Target::Update(_) => Some(FixHandler::TellMe),
        }
    }

    /// The fix of `target` that has the dependency manager install `tool`.
    pub(super) fn installs(&self, target: &Target, tool: &str) -> Option<FixKind> {
        self.list(target).into_iter().find(
            |kind| matches!(self.of(target, *kind), Some(FixHandler::Tool(its)) if its == tool),
        )
    }

    /// The fixes of `target`, in the order they are tried.
    pub(super) fn list(&self, target: &Target) -> Vec<FixKind> {
        match target {
            Target::Part(part) => (parts::packaged().iter())
                .find(|entry| entry.id == *part)
                .map_or_default(|entry| entry.fixes.clone()),
            Target::Tool(tool) => (self.need(tool).map(|need| need.kind).into_iter())
                .chain([FixKind::TellMe])
                .collect(),
            Target::Update(_) => vec![FixKind::TellMe],
        }
    }
}

/// What a fix is of.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Target {
    Part(PartId),
    /// What a tool needs, by the tool's name.
    Tool(String),
    /// The update of a tool that works, which needs my password. EVY only asks for it.
    Update(String),
}

impl Target {
    pub(super) fn subject(&self) -> String {
        match self {
            Target::Part(part) => part.as_str().to_owned(),
            Target::Tool(tool) => tool.clone(),
            Target::Update(tool) => format!("update:{tool}"),
        }
    }
}

/// One fix of a list, and how it went.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Tried {
    pub(super) kind: FixKind,
    pub(super) how: How,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum How {
    /// It ran, and the part does not work for this reason.
    Failed(String),
    /// Nothing is registered for it.
    NotAvailable,
    Skipped(String),
}

/// How the work on a part ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum End {
    /// It works. `None`: EVY did nothing for it.
    Ready(Option<FixKind>),
    /// It does not, and EVY runs on this agent instead.
    OtherAgent(RuntimeKind),
    /// Nothing is left to try. `because`: a fix said that nothing can help.
    Told { because: Option<String> },
    Held {
        /// What is held: a tool of `config/dependencies.json`, or a part.
        tool: String,
        reason: HoldReason,
        /// The fix that goes on when I say so.
        kind: Option<FixKind>,
    },
}

impl End {
    /// I stopped the fix of `kind`, which holds `tool`.
    pub(super) fn stopped(tool: String, kind: Option<FixKind>) -> End {
        End::Held {
            tool,
            reason: HoldReason::Stopped,
            kind,
        }
    }

    pub(super) fn works(&self) -> bool {
        matches!(self, End::Ready(_) | End::OtherAgent(_))
    }
}

/// Ends work that runs off the loop, and knows what that work could not end itself.
#[derive(Clone, Debug, Default)]
pub(super) struct Stopper {
    cancel: CancellationToken,
    left: Left,
    /// Why it was ended.
    why: Arc<OnceLock<String>>,
}

impl Stopper {
    /// `work` to its end, or `None` once [`Self::stop`] ended it and all it started that could be ended.
    pub(super) async fn run<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        self.cancel.run_until_cancelled(self.left.watch(work)).await
    }

    pub(super) fn stop(&self, why: String) {
        self.why.get_or_init(|| why);
        self.cancel.cancel();
    }

    /// What still runs of the work `by`, as I would find it.
    pub(super) fn running(&self, by: &By) -> Vec<String> {
        let mut left = self.left.running();
        if let By::Work { work, .. } = by {
            left.extend(work.still_running());
        }
        left
    }

    pub(super) fn why(&self) -> String {
        self.why.get().cloned().unwrap_or_default()
    }
}

/// The work of a fix that runs.
pub(super) struct Hand {
    pub(super) kind: FixKind,
    pub(super) by: By,
    pub(super) stopper: Stopper,
    /// What it said last.
    pub(super) step: Option<String>,
    /// When it last said something, or began.
    pub(super) heard_at: Instant,
}

#[derive(Clone)]
pub(super) enum By {
    /// [`FixWork::run`], as the operation `op`.
    Work { op: u64, work: Arc<dyn FixWork> },
    /// The dependency manager, which installs this tool or puts it back.
    Tool(String),
    /// The launch of the runtime.
    Launch,
    /// The preparation of a switch's target, as the operation of this number.
    Switch(u64),
    /// The switch to the other agent.
    OtherAgent,
}

pub(super) enum State {
    /// For its check, or for its next fix.
    Waiting,
    /// For a part it needs, which EVY does nothing for.
    Parked,
    Working(Hand),
    /// The check after a fix.
    Judging {
        /// `None`: I let EVY go on, and it looks how the part is first.
        kind: Option<FixKind>,
        /// What the fix said itself.
        failed: Option<String>,
        /// The operation that has to end first.
        op: Option<u64>,
    },
    Stopping {
        kind: Option<FixKind>,
        by: By,
        stopper: Stopper,
        then: AfterHand,
        /// What it left running, and when that is looked at next. `None`: it has not ended yet.
        left: Option<(Vec<String>, Instant)>,
    },
    Ended(End),
}

impl State {
    pub(super) fn judging(kind: Option<FixKind>, failed: Option<String>, op: Option<u64>) -> State {
        State::Judging { kind, failed, op }
    }
}

/// Why a fix is ended before it is done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AfterHand {
    /// I pressed Stop. This is what is held: a tool, or a part.
    Held(String),
    /// It failed, for this reason.
    Failed(String),
    /// What its part needs broke: it is made again after that works.
    Again,
}

/// The work on one part.
pub(super) struct Mend {
    pub(super) target: Target,
    /// What it is called in a sentence.
    pub(super) name: String,
    /// What is wrong, in a sentence without its full stop.
    pub(super) trouble: String,
    /// The place in the list of the next fix.
    pub(super) at: usize,
    pub(super) tried: Vec<Tried>,
    /// A download of one of them did not get through.
    pub(super) no_network: bool,
    /// It broke again too soon after EVY fixed it, so nothing was tried.
    pub(super) repeated: bool,
    /// How much of the model was there when I stopped its download.
    pub(super) got: Option<String>,
    /// What of it was not on this computer when EVY first started here, as I read it.
    pub(super) absent: Vec<String>,
    /// What I read when the version put back works.
    pub(super) did: Option<String>,
    /// What is wrong with the other agent, which cannot stand in for this one.
    pub(super) other: Option<String>,
    pub(super) state: State,
}

/// One message, and the parts it tells of.
pub(super) struct Fix {
    pub(super) subject: String,
    pub(super) mends: Vec<Mend>,
    /// Its [`Saved`], as the store has it.
    pub(super) kept: String,
}

/// A [`Fix`] as it is saved.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Saved(Vec<SavedMend>);

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedMend {
    target: Target,
    name: String,
    trouble: String,
    at: usize,
    tried: Vec<Tried>,
    no_network: bool,
    repeated: bool,
    got: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    absent: Vec<String>,
    other: Option<String>,
    /// The fix that was made, which counts as made.
    in_hand: Option<FixKind>,
    end: Option<End>,
}

/// What a task tells of the fix `op`.
pub(super) enum FixMsg {
    Step {
        op: u64,
        step: String,
    },
    /// `None`: it was ended ([`Stopper::stop`]).
    Ended {
        op: u64,
        result: Option<std::result::Result<(), FixFailed>>,
    },
    Judged {
        op: u64,
        result: std::result::Result<(), String>,
    },
}

/// Every fix that is not over, and what is known of the last ones.
pub(super) struct Fixes {
    pub(super) handlers: Handlers,
    pub(super) open: Vec<Fix>,
    /// The subject of the fix that a part joins which fails in the same round of checks.
    pub(super) round: Option<String>,
    /// The parts that a fix made work, each with when it broke after one.
    pub(super) mended: Vec<(PartId, Vec<Instant>)>,
}

impl Fixes {
    pub(super) fn new() -> Fixes {
        Fixes {
            handlers: Handlers::new(),
            open: Vec::new(),
            round: None,
            mended: Vec::new(),
        }
    }

    pub(super) fn mend(&self, target: &Target) -> Option<&Mend> {
        self.mends().find(|mend| mend.target == *target)
    }

    pub(super) fn mend_mut(&mut self, target: &Target) -> Option<&mut Mend> {
        self.find(|mend| mend.target == *target)
    }

    pub(super) fn find(&mut self, is: impl Fn(&Mend) -> bool) -> Option<&mut Mend> {
        let mut mends = self.open.iter_mut().flat_map(|fix| &mut fix.mends);
        mends.find(|mend| is(mend))
    }

    pub(super) fn targets(&self) -> Vec<Target> {
        self.mends().map(|mend| mend.target.clone()).collect()
    }

    pub(super) fn mends(&self) -> impl Iterator<Item = &Mend> {
        self.open.iter().flat_map(|fix| &fix.mends)
    }

    /// One runs, is stopping, or is about to.
    pub(super) fn in_hand(&self) -> bool {
        self.mends().any(Mend::goes_on)
    }

    pub(super) fn stopping(&self) -> bool {
        self.mends()
            .any(|mend| matches!(mend.state, State::Stopping { .. }))
    }

    /// Adds `mend` to the fix about the same, or, when it `joins`, to that of the round it failed in. Else
    /// it is a fix of its own.
    pub(super) fn add(&mut self, mend: Mend, joins: bool) {
        let subject = mend.target.subject();
        let round = self.round.clone().filter(|_| joins);
        let place = (self.open.iter())
            .position(|fix| fix.subject == subject || round.as_ref() == Some(&fix.subject));
        if let Some(at) = place {
            return self.open[at].mends.push(mend);
        }
        if joins {
            self.round = Some(subject.clone());
        }
        self.open.push(Fix {
            subject,
            mends: vec![mend],
            kept: String::new(),
        });
    }

    /// When something of a fix is due next. One that says nothing for `silent` is ended.
    pub(super) fn deadline(&self, silent: Duration) -> Option<Instant> {
        let due = self.mends().filter_map(|mend| match &mend.state {
            State::Working(hand) => Some(hand.heard_at + silent),
            State::Stopping { left, .. } => left.as_ref().map(|(_, at)| *at),
            _ => None,
        });
        due.min()
    }

    /// `told` is what the fix that put `tool` back did.
    pub(super) fn note_did(&mut self, tool: &str, told: &str) {
        for mend in self.works_with(tool) {
            mend.did = Some(told.to_owned());
        }
    }

    /// Those that the change of `tool` is for: several parts can run from it.
    pub(super) fn works_with(&mut self, tool: &str) -> impl Iterator<Item = &mut Mend> {
        let its = move |by: &By| matches!(by, By::Tool(name) if name == tool);
        let mends = self.open.iter_mut().flat_map(|fix| &mut fix.mends);
        mends.filter(move |mend| mend.works_by(its))
    }

    /// A fix made `part` work.
    pub(super) fn note_mended(&mut self, part: PartId) {
        if !self.mended.iter().any(|(of, _)| *of == part) {
            self.mended.push((part, Vec::new()));
        }
    }

    /// `part` broke at `now`: whether it did so too often, soon after a fix made it work.
    pub(super) fn broke_again(&mut self, part: PartId, now: Instant, limits: &FixSettings) -> bool {
        let Some((_, breaks)) = self.mended.iter_mut().find(|(of, _)| *of == part) else {
            return false;
        };
        breaks.retain(|at| now.duration_since(*at) <= limits.repeat_window);
        breaks.push(now);
        breaks.len() >= limits.repeats
    }
}

impl Mend {
    pub(super) fn new(target: Target, name: String, trouble: String) -> Mend {
        Mend {
            target,
            name,
            trouble,
            at: 0,
            tried: Vec::new(),
            no_network: false,
            repeated: false,
            got: None,
            absent: Vec::new(),
            did: None,
            other: None,
            state: State::Waiting,
        }
    }

    pub(super) fn goes_on(&self) -> bool {
        !matches!(self.state, State::Ended(_) | State::Parked)
    }

    pub(super) fn end(&self) -> Option<&End> {
        match &self.state {
            State::Ended(end) => Some(end),
            _ => None,
        }
    }

    /// Its message says that `held` waits for me, or will once what I stopped ended.
    pub(super) fn tells_of(&self, held: &str) -> bool {
        match &self.state {
            State::Ended(End::Held { tool, .. })
            | State::Stopping {
                then: AfterHand::Held(tool),
                ..
            } => tool == held,
            _ => false,
        }
    }

    /// Starts the list from its first fix.
    pub(super) fn begin_again(&mut self) {
        self.at = 0;
        self.tried.clear();
        self.no_network = false;
        self.repeated = false;
        self.did = None;
        self.other = None;
        self.state = State::Waiting;
    }

    /// The fix of `kind` is spent. `next`: it is the one at the place in the list.
    pub(super) fn spend(&mut self, kind: FixKind, how: How, next: bool) {
        self.tried.push(Tried { kind, how });
        self.at += usize::from(next);
    }

    /// The fixes that did not apply when it was their turn. They are not spent.
    pub(super) fn passed_over(&self) -> impl Iterator<Item = FixKind> {
        let skipped = |tried: &&Tried| matches!(tried.how, How::Skipped(_));
        self.tried.iter().filter(skipped).map(|tried| tried.kind)
    }

    pub(super) fn is_spent(&self, kind: FixKind) -> bool {
        let made = |tried: &Tried| tried.kind == kind && matches!(tried.how, How::Failed(_));
        self.tried.iter().any(made)
    }

    /// The fix of `kind` is the next one, unless it is spent or not in `list`. Whether it is. A message that
    /// is written anew does not know how far the list was.
    pub(super) fn goes_to(&mut self, kind: FixKind, list: &[FixKind]) -> bool {
        let place = list.iter().position(|of| *of == kind);
        let place = place.filter(|_| !self.is_spent(kind));
        self.at = place.unwrap_or(self.at);
        place.is_some()
    }

    /// Goes on from `kind`, which was passed over, through what of `list` is not spent.
    pub(super) fn go_back_to(&mut self, kind: FixKind, list: &[FixKind]) {
        self.at = (list.iter().position(|of| *of == kind)).unwrap_or(list.len());
        let later = |tried: &Tried| list.iter().skip(self.at).any(|of| *of == tried.kind);
        self.tried
            .retain(|tried| matches!(tried.how, How::Failed(_)) || !later(tried));
        self.state = State::Waiting;
    }

    /// Whether what runs for it is `by`.
    pub(super) fn works_by(&self, by: impl Fn(&By) -> bool) -> bool {
        match &self.state {
            State::Working(hand) => by(&hand.by),
            State::Stopping { by: hand, .. } => by(hand),
            _ => false,
        }
    }

    fn words(&self, kind: Option<FixKind>) -> &'static KindText {
        let texts = &REPAIR_TEXT.fix;
        match (kind, &self.target) {
            (None, _) => &texts.checking,
            (Some(kind), Target::Part(part)) => texts.of_part(*part, kind),
            (Some(kind), Target::Tool(_) | Target::Update(_)) => texts.of(kind),
        }
    }

    fn named(&self, text: &str) -> String {
        fill(text, &[("name", &self.name)])
    }

    /// What is done for it now. `step`: what its own launch or check says.
    pub(super) fn progress(&self, step: Option<&str>) -> Option<String> {
        let texts = &REPAIR_TEXT.fix;
        let (kind, step) = match &self.state {
            State::Ended(_) | State::Parked => return None,
            State::Stopping {
                left: Some((left, _)),
                ..
            } if !left.is_empty() => {
                return Some(fill(&texts.still_running, &[("left", &left.join(", "))]));
            }
            State::Stopping { .. } => return Some(texts.stopping.clone()),
            // Its own start installs it.
            State::Waiting | State::Judging { .. } if step.is_some() && !self.absent.is_empty() => {
                (Some(FixKind::Install), step)
            }
            State::Waiting | State::Judging { .. } => (None, step),
            State::Working(hand) => (Some(hand.kind), hand.step.as_deref().or(step)),
        };
        let doing = self.named(&self.words(kind).doing);
        Some(match step {
            Some(step) => fill(&texts.step, &[("doing", &doing), ("step", step)]),
            None => fill(&texts.going_on, &[("doing", &doing)]),
        })
    }

    /// What I read once it ended.
    pub(super) fn told(&self, end: &End) -> String {
        let texts = &REPAIR_TEXT.fix;
        match end {
            End::Ready(Some(FixKind::PutBack)) if let Some(did) = &self.did => did.clone(),
            // Nothing was put back.
            End::Ready(None | Some(FixKind::PutBack)) => {
                capitalized(&self.named(&texts.works_again))
            }
            End::Ready(Some(kind)) => {
                let did = self.named(&self.words(Some(*kind)).did);
                let name = capitalized(&self.name);
                fill(&texts.fixed, &[("did", &did), ("name", &name)])
            }
            End::OtherAgent(kind) => {
                let values = [
                    ("trouble", self.trouble.as_str()),
                    ("agent", kind.display_name()),
                ];
                fill(&texts.on_other_agent, &values)
            }
            End::Told { because: Some(why) } => {
                self.with_tried(&fill(&texts.told, &[("trouble", why)]))
            }
            End::Told { .. } if self.no_network => {
                let network = &texts.held.network;
                self.with_tried(&self.named(self.pick(&network.text, &network.tool)))
            }
            End::Told { .. } if let Some(other) = &self.other => {
                let values = [("trouble", self.trouble.as_str()), ("other", other)];
                self.with_tried(&fill(&texts.no_agent, &values))
            }
            End::Told { .. } => self.with_tried(&fill(&texts.told, &[("trouble", &self.trouble)])),
            End::Held { reason, kind, tool } => self.held_text(tool, reason, *kind),
        }
    }

    /// What stands for a part EVY needs, or for a tool only some tasks need.
    fn pick<'a>(&self, part: &'a str, tool: &'a str) -> &'a str {
        match self.target {
            Target::Part(_) => part,
            Target::Tool(_) | Target::Update(_) => tool,
        }
    }

    /// The fix of `kind` that I stopped was a download of the model.
    fn downloads(&self, kind: Option<FixKind>) -> bool {
        self.target == Target::Part(PartId::LocalModel)
            && (kind == Some(FixKind::Install) || self.got.is_some())
    }

    pub(super) fn held_text(
        &self,
        tool: &str,
        reason: &HoldReason,
        kind: Option<FixKind>,
    ) -> String {
        let texts = &REPAIR_TEXT.fix;
        if *reason == HoldReason::Stopped && self.downloads(kind) {
            let texts = &texts.held.download;
            return self.got.as_ref().map_or_else(
                || texts.text.clone(),
                |got| fill(&texts.text_at, &[("got", got)]),
            );
        }
        let held = match reason {
            HoldReason::Stopped => &texts.held.stopped,
            HoldReason::ClosedPrompt => &texts.held.closed_prompt,
            HoldReason::NoAdministrator { .. } => &texts.held.no_administrator,
            HoldReason::Network => &texts.held.network,
        };
        let command = match reason {
            HoldReason::NoAdministrator { command } => command.as_str(),
            _ => "",
        };
        let text = match (&self.target, reason) {
            (Target::Update(_), HoldReason::NoAdministrator { .. }) => &texts.update_unavailable,
            (Target::Update(_), _) => &texts.update_closed,
            _ => self.pick(&held.text, &held.tool),
        };
        let stopped = self.named(&self.words(kind).stopped);
        // What asked for a password is a tool of the part, which has a name of its own.
        let label = crate::deps::registry().and_then(|registry| registry.label(tool));
        let name = match (reason, label) {
            (HoldReason::Stopped, _) | (_, Err(_)) => self.name.as_str(),
            (_, Ok(label)) => label,
        };
        let values = [("stopped", &*stopped), ("name", name), ("command", command)];
        fill(text, &values)
    }

    fn with_tried(&self, text: &str) -> String {
        let ran = self
            .tried
            .iter()
            .filter(|t| matches!(t.how, How::Failed(_)));
        let did: Vec<String> = ran
            .map(|tried| self.named(&self.words(Some(tried.kind)).did))
            .collect();
        if did.is_empty() {
            return text.to_owned();
        }
        let tried = fill(&REPAIR_TEXT.fix.tried, &[("tried", &did.join(", "))]);
        format!("{text} {tried}")
    }

    /// What is wrong, and each fix of the list with how it went, one to a line.
    pub(super) fn details(&self) -> String {
        let texts = &REPAIR_TEXT.fix.record;
        let tried = self.tried.iter().map(|tried| {
            let how = match &tried.how {
                How::Failed(reason) => fill(&texts.failed, &[("reason", reason)]),
                How::NotAvailable => texts.not_available.clone(),
                How::Skipped(reason) => fill(&texts.skipped, &[("reason", reason)]),
            };
            let values = [("kind", tried.kind.as_str()), ("how", &how)];
            fill(&texts.line, &values)
        });
        let repeated = self.repeated.then(|| texts.repeated.clone());
        let lines: Vec<String> = ([self.trouble.clone()].into_iter())
            .chain(repeated)
            .chain(tried)
            .collect();
        lines.join("\n")
    }

    /// The answer that lets it go on, and its label.
    pub(super) fn go_on(&self) -> Option<(&'static str, &'static str)> {
        let texts = &REPAIR_TEXT.fix;
        match self.end()? {
            End::Ready(_) | End::OtherAgent(_) => None,
            End::Told { .. } => Some((TRY_AGAIN, &texts.try_again)),
            End::Held {
                reason: HoldReason::Stopped,
                kind,
                ..
            } if self.downloads(*kind) => Some((GO_ON, &texts.held.download.button)),
            End::Held { reason, kind, .. } => Some(match (reason, kind) {
                (
                    HoldReason::Stopped,
                    Some(FixKind::Install | FixKind::Reinstall | FixKind::DownloadAgain),
                ) => (GO_ON, &texts.held.stopped.button),
                (HoldReason::Stopped, _) => (GO_ON, &texts.try_again),
                (HoldReason::ClosedPrompt, _) => (ASK_AGAIN, &texts.held.closed_prompt.button),
                (HoldReason::NoAdministrator { .. }, _) => {
                    (TRY_AGAIN, &texts.held.no_administrator.button)
                }
                (HoldReason::Network, _) => (TRY_AGAIN, &texts.held.network.button),
            }),
        }
    }

    fn saved(&self) -> SavedMend {
        let (in_hand, end) = match &self.state {
            State::Working(hand) => (Some(hand.kind), None),
            // I stopped it, whether or not EVY sees it end.
            State::Stopping {
                then: AfterHand::Held(tool),
                kind,
                ..
            } => (None, Some(End::stopped(tool.clone(), *kind))),
            State::Stopping { kind, .. } | State::Judging { kind, .. } => (*kind, None),
            State::Waiting | State::Parked => (None, None),
            State::Ended(end) => (None, Some(end.clone())),
        };
        SavedMend {
            target: self.target.clone(),
            name: self.name.clone(),
            trouble: self.trouble.clone(),
            at: self.at,
            tried: self.tried.clone(),
            no_network: self.no_network,
            repeated: self.repeated,
            got: self.got.clone(),
            absent: self.absent.clone(),
            other: self.other.clone(),
            in_hand,
            end,
        }
    }
}

/// The answer to a message about a fix that I stopped.
const GO_ON: &str = "go_on";
/// After I closed the password prompt.
const ASK_AGAIN: &str = "ask_again";
const TRY_AGAIN: &str = "try_again";

impl Fix {
    pub(super) fn saved(&self) -> Saved {
        Saved(self.mends.iter().map(Mend::saved).collect())
    }

    /// The fix of the message about `subject`, as the last run left it in `kept`. What was in hand then
    /// is spent, but for the first install of what was never there: that goes on.
    pub(super) fn restored(subject: String, kept: String) -> Result<Fix> {
        let saved: Saved = serde_json::from_str(&kept).context("reading how far a fix is")?;
        let mends = saved.0.into_iter().map(|saved| {
            let mut mend = Mend {
                target: saved.target,
                name: saved.name,
                trouble: saved.trouble,
                at: saved.at,
                tried: saved.tried,
                no_network: saved.no_network,
                repeated: saved.repeated,
                got: saved.got,
                absent: saved.absent,
                did: None,
                other: saved.other,
                state: saved.end.map_or(State::Waiting, State::Ended),
            };
            let first = |kind: &FixKind| *kind == FixKind::Install && !mend.absent.is_empty();
            if let Some(kind) = saved.in_hand.filter(|kind| !first(kind)) {
                let reason = REPAIR_TEXT.fix.record.interrupted.clone();
                mend.spend(kind, How::Failed(reason), true);
            }
            mend
        });
        let mends = mends.collect();
        Ok(Fix {
            subject,
            mends,
            kept,
        })
    }
}

/// Why a fix that said nothing for `limit` is ended.
pub(super) fn silent(limit: Duration) -> String {
    let minutes = limit.as_secs().div_ceil(60).to_string();
    fill(&REPAIR_TEXT.fix.record.silent, &[("minutes", &minutes)])
}

/// `text` with a capital first letter.
fn capitalized(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().into_iter().flat_map(char::to_uppercase);
    first.chain(letters).collect()
}
