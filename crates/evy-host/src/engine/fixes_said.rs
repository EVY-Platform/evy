//! The message of a fix: what is wrong, what EVY does about it and what it did, and my answers to it.

use std::collections::BTreeSet;

use evy_contracts::fill;
use evy_contracts::installs::ToolAction;
use evy_contracts::messages::{HoldReason, MessageButton, MessageKind, STOP_FIX, SettingsPage};
use evy_contracts::parts::{FixKind, PartId, REPAIR_TEXT};

use super::Core;
use super::fixes_state::{AfterHand, By, End, Fix, FixHandler, Mend, State, Target};
use super::messages_state::Saying;
use super::turn::Turn;
use crate::api::StoreName;
use crate::config::Component;
use crate::config::endpoints::OllamaManagement;

impl Core {
    /// My answer `choice` to the message about `subject`.
    pub(super) fn answer_fix(&mut self, subject: &str, choice: &str) {
        let Some(fix) = self.fixes.open.iter().find(|fix| fix.subject == subject) else {
            return;
        };
        let stops = choice == STOP_FIX;
        let asked = |mend: &&Mend| {
            if stops {
                mend.goes_on() && !matches!(mend.state, State::Stopping { .. })
            } else {
                mend.go_on().is_some_and(|(its, _)| its == choice)
            }
        };
        let targets: Vec<Target> = (fix.mends.iter().filter(asked))
            .map(|mend| mend.target.clone())
            .collect();
        for target in targets {
            if stops {
                self.stop_fix(&target);
            } else {
                self.let_go_on(&target);
            }
        }
    }

    pub(super) fn stop_fix(&mut self, target: &Target) {
        let by = match self.fixes.mend(target).map(|mend| &mend.state) {
            Some(State::Working(hand)) => Some(hand.by.clone()),
            _ => self.own_start_of(target),
        };
        if matches!(by, Some(By::Launch)) && self.stop_browser_install_of_launch() {
            return;
        }
        let agent = match target {
            Target::Part(part) => part.as_agent(),
            Target::Tool(_) | Target::Update(_) => None,
        };
        let tool = match by {
            Some(By::Launch | By::Switch(_)) => {
                (agent.unwrap_or(self.kind).features_program()).to_owned()
            }
            Some(By::Tool(tool)) => tool,
            Some(By::Work { .. } | By::OtherAgent) | None => target.subject(),
        };
        let line = format!("I stopped the fix of {}", target.subject());
        self.log.info(Component::Engine, line);
        if self.keep_hold(&tool, &HoldReason::Stopped) {
            self.end_hand(target, AfterHand::Held(tool));
        }
    }

    /// What held `target` is over, because I say so: it goes on where it was, or from the start of its
    /// list when nothing was left to try.
    fn let_go_on(&mut self, target: &Target) {
        let Some(end) = self.fixes.mend(target).and_then(Mend::end).cloned() else {
            return;
        };
        if let Target::Update(tool) = target {
            self.release_update(tool);
            return (self.tools).ask(tool, ToolAction::Update);
        }
        if matches!(target, Target::Part(part) if part.as_agent().is_some()) {
            // Whatever ended the change to it, it may stand in again.
            self.health.failed_agents.remove(&self.other_agent());
        }
        let kind = match end {
            End::Held { tool, reason, kind } => {
                if !self.clear_hold(&tool, &reason) {
                    return;
                }
                kind
            }
            End::Told { .. } | End::Ready(_) | End::OtherAgent(_) => {
                if let Target::Part(part) = *target {
                    self.end_waits(part);
                    self.fixes.mended.retain(|(of, _)| *of != part);
                }
                if let Some(mend) = self.fixes.mend_mut(target) {
                    mend.begin_again();
                }
                None
            }
        };
        let list = self.fixes.handlers.list(target);
        let handler = kind.and_then(|kind| self.fixes.handlers.of(target, kind));
        let goes_straight = matches!(
            handler,
            Some(
                FixHandler::Work(_)
                    | FixHandler::Tool(_)
                    | FixHandler::PutBack
                    | FixHandler::OtherAgent
            )
        ) && (kind.zip(self.fixes.mend_mut(target)))
            .is_some_and(|(kind, mend)| mend.goes_to(kind, &list));
        match *target {
            // I stopped its first install, which is no fix of its list.
            Target::Part(PartId::Classifier) if kind == Some(FixKind::Install) => {
                self.start_checker();
                self.set_state(target, State::Waiting);
            }
            Target::Part(part) if !goes_straight => {
                let op = self.prove(part);
                self.set_state(target, State::judging(kind, None, op));
            }
            _ => self.set_state(target, State::Waiting),
        }
    }

    /// Writes each fix down with its message, where anything of it changed.
    pub(super) fn show_fixes(&mut self) {
        for at in (0..self.fixes.open.len()).rev() {
            self.show_fix(at);
        }
    }

    fn show_fix(&mut self, at: usize) {
        let fix = &self.fixes.open[at];
        let subject = fix.subject.clone();
        let over = fix.mends.iter().all(|m| m.end().is_some_and(End::works));
        let saying = self.saying_of(fix, !over);
        let kept = match serde_json::to_string(&fix.saved()) {
            Ok(kept) => kept,
            Err(e) => return self.store_failed(StoreName::Chat, &e.into()),
        };
        let shown = self.open_message(MessageKind::Fix, &subject);
        let (message, new) = if let Some(open) = shown {
            let message = saying.over(open);
            let new = message != *open;
            (message, new)
        } else {
            let now = self.clock.now_ms();
            (saying.new_message(now, self.waiting.first()), true)
        };
        if !new && kept == fix.kept {
            return;
        }
        if let Err(error) = self.store.save_fix(&message, &kept) {
            return self.store_failed(StoreName::Chat, &error);
        }
        self.fixes.open[at].kept = kept;
        if new {
            self.show_message(message);
        }
        if over {
            self.fixes.open.remove(at);
        }
    }

    /// Whether another address or model is what helps: EVY repairs nothing on another computer, nor a
    /// model that works and is too slow here.
    fn needs_another_model(&self, mend: &Mend) -> bool {
        let Some(End::Told { because }) = mend.end() else {
            return false;
        };
        let here = self.config.settings.model().ollama().management() == OllamaManagement::Local;
        match mend.target {
            Target::Part(PartId::LocalModel) => !here || because.is_some(),
            Target::Part(PartId::Ollama) => !here,
            _ => false,
        }
    }

    fn saying_of(&self, fix: &Fix, open: bool) -> Saying {
        let texts = &REPAIR_TEXT.fix;
        let going: Vec<&Mend> = fix.mends.iter().filter(|mend| mend.goes_on()).collect();
        let first = fix.is_first_start();
        let mut lines: Vec<String> = Vec::new();
        lines.extend(fix.installing());
        // What is installed for the first time is no trouble.
        let broke = going.iter().filter(|mend| !first || !mend.is_expected());
        let troubles: Vec<&str> = broke.map(|mend| mend.trouble.as_str()).collect();
        if !troubles.is_empty() {
            let values = [("trouble", &*troubles.join(". "))];
            lines.push(fill(&texts.working, &values));
        }
        lines.extend(fix.mends.iter().filter_map(|mend| match &mend.state {
            // It never broke: it waits for what is told of, or works now.
            State::Parked | State::Ended(End::Ready(_)) if first => None,
            State::Parked => Some(mend.told(&End::Told { because: None })),
            _ => Some(mend.told(mend.end()?)),
        }));
        if lines.is_empty() {
            lines.push(REPAIR_TEXT.first_start.ready.clone());
        }
        let progress: Vec<String> = (going.iter())
            .filter_map(|mend| {
                let status = match mend.target {
                    Target::Part(part) => self.part_now(part),
                    Target::Tool(_) | Target::Update(_) => None,
                };
                if first && self.is_in_line(mend, status.as_ref()) {
                    return None;
                }
                mend.progress(status.and_then(|status| status.step).as_deref())
            })
            .collect();
        let stopping = (going.iter()).any(|m| matches!(m.state, State::Stopping { .. }));
        let mut buttons = Vec::new();
        if !stopping {
            if !going.is_empty() {
                buttons.push(MessageButton::answer(STOP_FIX, &texts.stop));
            }
            let mut offered = BTreeSet::new();
            for (choice, label) in fix.mends.iter().filter_map(Mend::go_on) {
                if offered.insert(choice) {
                    buttons.push(MessageButton::answer(choice, label));
                }
            }
            if fix.mends.iter().any(|mend| self.needs_another_model(mend)) {
                let label = &texts.change_model;
                buttons.push(MessageButton::open(SettingsPage::Model, label));
            }
        }
        let details: Vec<String> = fix.mends.iter().map(Mend::details).collect();
        let paused = self.turn.as_ref().filter(|turn| Turn::paused(turn));
        Saying {
            kind: MessageKind::Fix,
            subject: fix.subject.clone(),
            conversation: paused.map(|turn| turn.conversation_id.clone()),
            text: lines.join("\n"),
            progress: (!progress.is_empty()).then(|| progress.join("\n")),
            buttons,
            details: Some(details.join("\n")),
            open,
        }
    }
}
