//! A task that waits for a part EVY needs, and goes on by itself.
//!
//! [`Core::pause_turn`] shuts every way in and stops the agent, with whatever it still ran. The task stays
//! [`Core::turn`](super::Core) in [`TurnPhase::Paused`], so nothing else starts, and its rows stay saved.
//! [`Core::resume_turn`] is called after every input and lets it go on once the parts work, the fix it
//! waits for is over and I answered for each change that may have happened ([`super::recover`]). It goes on
//! in the agent's own chat, or starts again from my message when that chat is gone.

use evy_contracts::Denial;
use evy_contracts::fill;
use evy_contracts::parts::{Blocked, REPAIR_TEXT, troubles};

use super::audit::Code;
use super::browser_state::BROWSER;
use super::fixes::Wanted;
use super::launched::ToolCalls;
use super::messages_state::Saying;
use super::turn::{SessionPlan, Turn};
use super::turn_state::{PauseCause, Resume, TurnEnd, TurnPhase};
use super::{AfterStop, Core, Preparation, StartReason};
use crate::api::{ChunkKind, Event};
use crate::config::Component;
use crate::store::Store;

/// Between what the reply had and what comes after it.
const BREAK: &str = "\n\n";

impl Turn {
    pub(super) fn paused(&self) -> bool {
        matches!(self.phase, TurnPhase::Paused { .. })
    }
}

/// The first part of `blocked` that is not ready, as a reason to pause.
fn part_of(blocked: &Blocked) -> Option<PauseCause> {
    match blocked {
        Blocked::Failed { parts } | Blocked::GettingReady { parts } => {
            parts.first().map(|part| PauseCause::Part(part.id))
        }
        _ => None,
    }
}

impl Core {
    /// The first part that is not ready, as a reason to pause.
    pub(super) fn part_in_the_way(&self) -> Option<PauseCause> {
        part_of(&self.blocked_by_parts()?)
    }

    /// Pauses the running turn when a part it needs failed. Called after every input.
    pub(super) fn pause_for_parts(&mut self) {
        let runs = (self.turn.as_ref()).is_some_and(|turn| !turn.paused() && !turn.cancelling);
        if runs
            && let Some(failed @ Blocked::Failed { .. }) = self.blocked_by_parts()
            && let Some(cause) = part_of(&failed)
        {
            self.pause_turn(cause, None);
        }
    }

    /// The turn would fail with `error`, unless a part turns out to be to blame.
    pub(super) fn check_then_fail(&mut self, error: String) {
        let end = TurnEnd::Failed {
            error,
            cancelled: false,
        };
        self.pause_turn(PauseCause::Checking, Some(end));
    }

    /// Pauses the turn for `cause`. `then` is how it ends if every part works. In this order: no step is
    /// allowed any more, the agent and its credentials end, and only then am I told. A scheduled run that
    /// reached no agent is withdrawn instead, and comes up again when it can run.
    pub(super) fn pause_turn(&mut self, cause: PauseCause, then: Option<TurnEnd>) {
        let Some(turn) = self.turn.as_ref().filter(|turn| !turn.paused()) else {
            return;
        };
        let unclaimed = turn.scheduled.as_ref().is_some_and(|run| !run.claimed);
        if turn.cancelling || self.closing.is_some() || unclaimed {
            match then {
                Some(end) => self.finish_turn(end),
                None if unclaimed => drop(self.retire_turn()),
                None => {}
            }
            return;
        }
        let line = match &cause {
            PauseCause::Part(part) => format!("{} is not ready", part.as_str()),
            PauseCause::Fix(fix) => fix.why.clone(),
            PauseCause::Checking => "checking every part first".to_owned(),
        };
        let line = format!("pausing the turn in {}: {line}", turn.conversation_id);
        self.log.info(Component::Engine, line);
        self.shut_out();
        self.end_open_steps();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let resume = (turn.life.chat.clone())
            .map_or(Resume::Send, |session_id| Resume::Continue { session_id });
        let judged = then.is_some();
        turn.phase = TurnPhase::Paused {
            resume,
            cause,
            then,
        };
        self.start_again_paused();
        if judged {
            self.check_every_part();
        } else {
            self.tell_paused();
        }
    }

    /// Starts the agent of the paused turn again. Without a connection it is gone, and what follows is
    /// under way.
    pub(super) fn start_again_paused(&mut self) {
        if self.conn().is_none() {
            return;
        }
        if let Some(conn) = self.take_conn() {
            let start = AfterStop::Start {
                kind: self.kind,
                reason: StartReason::Supervised,
                preparation: Preparation::Skip,
            };
            self.stop(Some(conn), self.kind, start);
        }
    }

    /// Nothing of the turn is let through any more, and nothing it asked for is answered later.
    fn shut_out(&mut self) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let waiting = turn.approvals.waiting_steps();
        turn.life.not_started.extend(waiting);
        turn.life.carries_on = false;
        turn.life.asked = None;
        self.drop_browser_calls();
        self.retire_approvals(Denial::Paused, Code::Cancelled);
        if let Some(launched) = self.launched.as_mut() {
            launched.abandon_open();
        }
        self.tool_server.publish(|stamp| stamp.turn = None);
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let (withdrawn, generation) = (turn.steering.cut(), turn.generation);
        self.end_calls_of(generation);
        if let Some(message_id) = withdrawn {
            self.drop_withdrawn(&message_id);
        }
    }

    /// Says in the turn's chat why it waits, and asks what only I can tell.
    fn tell_paused(&mut self) {
        let Some(TurnPhase::Paused { cause, .. }) = self.turn.as_ref().map(|turn| &turn.phase)
        else {
            return;
        };
        let paused = |why: &str| fill(&REPAIR_TEXT.paused.paused, &[("why", why)]);
        let text = match (cause, self.blocked_by_parts()) {
            (PauseCause::Fix(fix), _) => paused(&fix.why),
            (_, Some(Blocked::Failed { parts } | Blocked::GettingReady { parts })) => {
                paused(&troubles(&parts))
            }
            _ => return,
        };
        self.tell(text);
        self.ask_unsure();
    }

    /// Says `text` in the turn's chat.
    fn tell(&mut self, text: String) {
        if let Some(turn) = &self.turn {
            let (chat, about) = (turn.conversation_id.clone(), turn.turn_id.clone());
            self.say(Saying::notice(chat, about, text));
        }
    }

    /// Adds `text` to the turn's reply, as a paragraph of its own.
    pub(super) fn add_to_reply(&mut self, text: &str) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let apart = turn.reply.is_empty() || turn.reply.ends_with(BREAK);
        let text = format!("{}{text}", if apart { "" } else { BREAK });
        turn.reply.push_str(&text);
        let conversation_id = turn.conversation_id.clone();
        self.emit(Event::Chunk {
            conversation_id,
            kind: ChunkKind::Message,
            text,
        });
    }

    /// Lets the paused turn go on, once nothing is in its way. Called after every input.
    pub(super) fn resume_turn(&mut self) {
        let Some(TurnPhase::Paused { cause, then, .. }) = self.turn.as_ref().map(|t| &t.phase)
        else {
            return;
        };
        if self.closing.is_some() || self.stop.get().is_some() {
            return;
        }
        if then.is_some() {
            return self.judge_end();
        }
        let for_browser = matches!(cause, PauseCause::Fix(fix) if fix.tool == BROWSER);
        if let PauseCause::Fix(fix) = cause {
            match self.wanted_fix(&fix.tool) {
                Wanted::Waits(_) => return,
                Wanted::Refused(told) => return self.fail_turn(told),
                Wanted::Nothing => {}
            }
        }
        // A switch that lets the task finish does not hold it up.
        let changing = self.tools.holding().is_some() || self.choosing.change.is_some();
        if changing || self.blocked_by_parts().is_some() || self.ask_unsure() {
            return;
        }
        if self.stop.get().is_none() && !(for_browser && self.starts_for_browser()) {
            self.go_on();
        }
    }

    /// The turn would fail: it does when every part works, and waits for the one that does not.
    fn judge_end(&mut self) {
        let blocked = self.blocked_by_parts();
        let failed = matches!(blocked, Some(Blocked::Failed { .. }));
        if !failed && (blocked.is_some() || self.checks_due()) {
            return;
        }
        // Parts that are only being checked ended above: one that is in the way here failed.
        let part = blocked.as_ref().and_then(part_of);
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let TurnPhase::Paused { cause, then, .. } = &mut turn.phase else {
            return;
        };
        let end = then.take();
        if let Some(part) = part {
            *cause = part;
            turn.told = None;
            turn.approvals.returned = None;
            return self.tell_paused();
        }
        if let Some(told) = turn.told.clone() {
            self.tell(told);
        }
        if let Some(end) = end {
            self.finish_turn(end);
        }
    }

    /// The turn goes on as another generation: every answer from before is for one that is gone.
    fn go_on(&mut self) {
        let model = (self.launched.as_ref()).and_then(|launched| launched.model.clone());
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let TurnPhase::Paused { resume, cause, .. } = &turn.phase else {
            return;
        };
        let (resume, restored) = (resume.clone(), *cause == PauseCause::Checking);
        turn.approvals = std::mem::take(&mut turn.approvals).after_pause();
        turn.calls = ToolCalls::default();
        turn.last_change = None;
        if let Some(model) = model {
            turn.model = model;
        }
        let asked = turn.scheduled.is_none().then(|| turn.said());
        if let Some(asked) = asked {
            self.defer_intent(asked);
        }
        let texts = &REPAIR_TEXT.paused;
        match resume {
            Resume::Send => {
                let text = if restored {
                    &texts.again
                } else {
                    &texts.carries_on
                };
                self.tell(text.clone());
                self.open_chat(None);
            }
            Resume::Continue { session_id } => self.open_chat(Some(session_id)),
            Resume::Again => self.open_new_chat(),
        }
    }

    /// The chat of a paused task is another agent's, or was made with another model: the task starts again
    /// from my message, and nothing I allowed in it holds.
    pub(super) fn leave_own_chat(&mut self) {
        if let Some(turn) = self.turn.as_mut()
            && let TurnPhase::Paused { resume, .. } = &mut turn.phase
            && matches!(resume, Resume::Continue { .. })
        {
            *resume = Resume::Again;
            turn.life.begins_again();
        }
    }

    /// EVY changed agent under the paused turn.
    pub(super) fn move_turn(&mut self) {
        if let Some(turn) = self.turn.as_mut() {
            turn.runtime = self.kind;
        }
        self.leave_own_chat();
    }

    /// Opens the turn's chat: the agent's own one `session_id`, or as for a new turn.
    fn open_chat(&mut self, session_id: Option<String>) {
        let Some(chat_id) = self.turn.as_ref().map(|turn| turn.conversation_id.clone()) else {
            return;
        };
        let Some(chat) = self.read_chat(&chat_id) else {
            return;
        };
        let base: Vec<String> = chat.history.iter().map(|turn| turn.id.clone()).collect();
        let hash = Store::history_hash(&base);
        let mut job = self.session_job(&chat_id, chat.history, chat.session.as_ref(), hash);
        let carries_on = session_id.is_some();
        if let Some(session_id) = session_id {
            job.plan = SessionPlan::Resume(session_id);
        }
        let (op, open) = self.open_session(job);
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        turn.life.carries_on = carries_on;
        turn.generation = op;
        // What came into the chat meanwhile is not in the agent's own one.
        if !carries_on {
            turn.base = base;
        }
        turn.phase = TurnPhase::Session { op, _open: open };
        // A reading for the generation before would never be taken.
        if let Some(message_id) = turn.steering.cut() {
            self.drop_withdrawn(&message_id);
        }
        self.read_put_off();
    }

    /// The turn waits for the agent's own chat, to go on in it.
    pub(super) fn loads_own_chat(&self) -> bool {
        (self.turn.as_ref()).is_some_and(|turn| turn.life.carries_on && !turn.cancelling)
    }

    /// The agent's own chat does not load, for `error`: the task starts again from my message, and
    /// nothing I allowed in it holds.
    pub(super) fn start_again(&mut self, error: &anyhow::Error) {
        let line = format!("{error:#}; starting the task again");
        self.log.warn(Component::Engine, line);
        if let Some(turn) = self.turn.as_mut() {
            turn.life.begins_again();
        }
        self.open_new_chat();
    }

    /// The task starts again from my message, and I am told so.
    fn open_new_chat(&mut self) {
        self.tell(REPAIR_TEXT.paused.again.clone());
        self.open_chat(None);
    }

    /// The prompt of a turn that goes on in the agent's own chat. `None`: a store failed, and EVY stops.
    pub(super) fn carry_on_text(&mut self) -> Option<String> {
        let turn = self.turn.as_mut()?;
        let not_started = std::mem::take(&mut turn.life.not_started);
        turn.life.carries_on = false;
        let prompt = self.resume_prompt(&not_started)?;
        self.add_break();
        self.tell(REPAIR_TEXT.paused.carries_on.clone());
        Some(prompt)
    }

    /// What the agent says next is a paragraph of its own.
    fn add_break(&mut self) {
        if self
            .turn
            .as_ref()
            .is_some_and(|turn| !turn.reply.is_empty())
        {
            self.add_to_reply("");
        }
    }

    /// EVY quits. My paused task keeps its rows and its open questions, and starts again with EVY. A
    /// scheduled run ends as interrupted.
    pub(super) fn leave_paused(&mut self) {
        let Some(turn) = self.turn.take() else {
            return;
        };
        if let Some(run) = &turn.scheduled {
            self.interrupt_run(&run.occurrence, &run.version);
        }
    }
}
