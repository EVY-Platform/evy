//! The other agent stands in for the one I chose while that does not work. The last fix of an agent goes
//! there with a switch that keeps my choice ([`Core::begin_switch`]), and EVY returns by itself.
//!
//! My agent is tried again while nothing runs ([`Core::come_back`]): at each check for new versions, when
//! another copy of it is found, and when I press the button of the message. A newer version of it is
//! installed first. The agent that stands in runs on meanwhile.

use anyhow::Result;
use evy_contracts::fill;
use evy_contracts::installs::UpdateState;
use evy_contracts::messages::{MessageButton, MessageKind};
use evy_contracts::parts::{PartId, REPAIR_TEXT, StandIn};
use evy_contracts::runtime_names::RuntimeKind;

use super::Core;
use super::fixes_state::{Stopper, Target};
use super::messages_state::Saying;
use super::standing_state::{Copies, STANDING_IN, TRY_MINE};
use crate::api::StoreName;
use crate::config::Component;
use crate::deps::installs::MESSAGES;
use crate::deps::manager::ManagedTool;
use crate::deps::provider::Resolved;
use crate::store::settings_keys;

fn is_not_working(kind: RuntimeKind, reason: &str) -> String {
    let values = [
        ("name", kind.display_name()),
        ("reason", reason.trim_end_matches('.')),
    ];
    fill(&REPAIR_TEXT.states.not_working, &values)
}

impl Core {
    /// The agent EVY uses: the one that stands in, or else the one I chose.
    pub(super) fn in_use(&self) -> RuntimeKind {
        (self.standing.agent()).map_or(self.selected, |other| other.agent)
    }

    pub(super) fn other_agent(&self) -> RuntimeKind {
        let mut kinds = RuntimeKind::ALL.into_iter();
        kinds.find(|kind| *kind != self.kind).unwrap_or(self.kind)
    }

    /// What is wrong with the agent that is not in use, as far as is known.
    pub(super) fn other_trouble(&self) -> Option<String> {
        let other = self.other_agent();
        let reason = self.health.failed_agents.get(&other)?;
        Some(is_not_working(other, reason))
    }

    /// Whether the other agent can stand in for the one in use. The error says why not.
    pub(super) fn may_change_agent(&self) -> Result<(), String> {
        if let Some(trouble) = self.other_trouble() {
            return Err(trouble);
        }
        let other = Target::Part(PartId::agent(self.other_agent()));
        match self.hold_of(&other) {
            Some(_) => Err(MESSAGES.stopped.trim_end_matches('.').to_owned()),
            None => Ok(()),
        }
    }

    /// EVY changed from the agent `from` to `to` by itself: saves that it stands in, or that mine is back.
    pub(super) fn stand_in(&mut self, from: RuntimeKind, to: RuntimeKind) -> Result<()> {
        if to == self.selected {
            self.standing.set(&self.store, None)?;
            self.note_version(to, true)?;
            self.tell_back(to);
            return Ok(());
        }
        let reason = self.health.failed_agents.get(&from).cloned();
        let reason = reason.unwrap_or_default();
        let agent = StandIn { agent: to, reason };
        self.standing.set(&self.store, Some(agent))?;
        self.note_version(from, false)?;
        let copies = self.copies_of(from);
        self.standing.seen = self.tools.looked().then_some(copies);
        Ok(())
    }

    /// Remembers that the version of `kind` that is there does not work, or forgets it as it `works`. EVY
    /// does not update to a remembered one by itself. One that EVY went back from is remembered already.
    fn note_version(&mut self, kind: RuntimeKind, works: bool) -> Result<()> {
        let mut known = Vec::new();
        for tool in 0..self.tools.all().len() {
            if !self.tools.all()[tool].judges.contains(&kind) {
                continue;
            }
            let entry = self.tools.entry_mut(tool);
            let version = entry.program().and_then(|program| program.version.clone());
            let failed = &mut entry.known.failed_version;
            if works && *failed == version {
                *failed = None;
            } else if !works && failed.is_none() {
                *failed = version;
            } else {
                continue;
            }
            known.push(entry.known.clone());
        }
        self.store.save_tool_updates(&known)
    }

    fn tell_back(&mut self, mine: RuntimeKind) {
        let name = mine.display_name();
        let programs = self.adapter(mine).programs();
        let its = programs.into_iter().find(|p| p.tool == mine.as_str());
        let version = match its.and_then(|program| program.version) {
            Some(version) => format!("{name} {version}"),
            None => name.to_owned(),
        };
        let values = [("version", version.as_str()), ("agent", name)];
        let text = fill(&REPAIR_TEXT.stand_in.back, &values);
        self.say(Saying::news(mine.as_str().to_owned(), text));
    }

    /// I pick the agent `to` while another stands in for mine. That one becomes my choice, and nothing
    /// starts again. My own is tried.
    pub(super) fn choose_while_standing_in(&mut self, to: RuntimeKind) {
        if to == self.selected {
            return self.try_mine();
        }
        let key = settings_keys::selected_runtime();
        let saved = (self.store.set_setting(key, to.as_str()))
            .and_then(|()| self.standing.set(&self.store, None));
        if let Err(e) = saved {
            return self.store_failed(StoreName::Chat, &e.context("saving the selection"));
        }
        self.log
            .info(Component::Engine, format!("I chose {to}, which is in use"));
        self.selected = to;
        self.snap.switch = None;
    }

    /// I ask whether my agent works again.
    pub(super) fn try_mine(&mut self) {
        self.standing.look_again();
    }

    /// Says that another agent stands in for mine, once it works, until none does. Then tries mine when
    /// that is due, and returns to it when it passed. Called after every input.
    pub(super) fn come_back(&mut self) {
        let Some(other) = self.standing.agent().cloned() else {
            let open = self.open_message(MessageKind::Notice, STANDING_IN).cloned();
            if let Some(open) = open {
                self.close_message(open);
            }
            return;
        };
        if self.closing.is_some() || self.stop.get().is_some() {
            return;
        }
        if self.kind == other.agent && self.proved().is_some() {
            self.show_standing_in(&other);
        }
        let mine = self.selected;
        let its = |tool: &usize| self.tools.all()[*tool].judges.contains(&mine);
        let its: Vec<usize> = (0..self.tools.all().len()).filter(its).collect();
        let pending = |tool: &usize| self.tools.entry(*tool).pending().is_some();
        if !self.quiet() || self.tools.running().is_some() || its.iter().any(pending) {
            return;
        }
        if self.standing.returns {
            self.standing.returns = false;
            return self.begin_switch(mine, true, Stopper::default());
        }
        if !self.standing.looks {
            return;
        }
        let uses = self.tool_uses();
        let newer = its.iter().copied().find(|tool| {
            self.tools.update_state(*tool, &uses) == UpdateState::Available
                && self.may_update(*tool)
        });
        match newer {
            Some(tool) => self.tools.queue_update(tool),
            None => self.tools.ask_try(mine, &[]),
        }
        self.start_tool_work();
    }

    fn show_standing_in(&mut self, other: &StandIn) {
        let texts = &REPAIR_TEXT.stand_in;
        let agent = self.selected.display_name();
        let values = [
            ("agent", agent),
            ("other", other.agent.display_name()),
            ("reason", other.reason.trim_end_matches('.')),
        ];
        let progress = self.standing.looks.then(|| {
            let doing = fill(&REPAIR_TEXT.fix.checking.doing, &[("name", agent)]);
            fill(&REPAIR_TEXT.fix.going_on, &[("doing", &doing)])
        });
        let label = fill(&texts.try_again, &[("agent", agent)]);
        self.say(Saying {
            conversation: self.turn.as_ref().map(|turn| turn.conversation_id.clone()),
            progress,
            buttons: vec![MessageButton::answer(TRY_MINE, &label)],
            open: true,
            ..Saying::news(STANDING_IN.to_owned(), fill(&texts.notice, &values))
        });
    }

    /// EVY may update `tool`, as it looks whether it can return to my agent, which runs from it.
    pub(super) fn returns_by(&self, tool: &ManagedTool) -> bool {
        self.standing.looks && tool.judges.contains(&self.selected)
    }

    /// The copies that the agent `kind` itself runs from.
    fn copies_of(&self, kind: RuntimeKind) -> Copies {
        let tools = self.tools.all().iter().enumerate();
        let its = tools.filter(|(_, tool)| tool.judges.contains(&kind));
        let found = its.filter_map(|(at, _)| self.tools.entry(at).program());
        (found.map(|program| (program.program.clone(), program.version.clone()))).collect()
    }

    /// The tools were looked at. Another copy of my agent than the one that does not work is tried.
    pub(super) fn note_mine_changed(&mut self) {
        if self.standing.agent().is_none() || !self.tools.looked() {
            return;
        }
        let now = self.copies_of(self.selected);
        match &self.standing.seen {
            Some(seen) if *seen != now => self.standing.look_again(),
            Some(_) => {}
            None => self.standing.seen = Some(now),
        }
    }

    /// The agent `kind` was tried beside the one in use. EVY returns to mine when it works.
    pub(super) fn on_mine_tried(&mut self, kind: RuntimeKind, ran: &Result<Vec<Resolved>, String>) {
        if !self.standing.is_for(kind) {
            return;
        }
        self.standing.looks = false;
        match ran {
            Ok(_) => {
                self.standing.returns = true;
                self.health.failed_agents.remove(&kind);
            }
            Err(why) => {
                if let Err(e) = self.standing.set_reason(&self.store, why.clone()) {
                    self.store_failed(StoreName::Chat, &e);
                }
                self.agent_failed(kind, why.clone());
                let now = self.copies_of(kind);
                let pending = |tool: usize| self.tools.entry(tool).pending().is_some();
                let mut tools = self.tools.all().iter().enumerate();
                // One that is put back is the copy that was known before.
                if !tools.any(|(at, tool)| tool.judges.contains(&kind) && pending(at)) {
                    self.standing.seen = Some(now);
                }
            }
        }
    }
}
