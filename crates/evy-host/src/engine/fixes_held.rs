//! What of a fix waits for me: a fix I stopped, and a password I did not enter.
//!
//! Each is written to `local.json` before anything else happens, and every [`InstallHolds`] of the tool
//! has it too, so nothing installs it. It ends with the button of its message ([`Core::answer_fix`]), or
//! when the tool is there after all.

use anyhow::Result;
use evy_contracts::messages::HoldReason;
use evy_contracts::parts::{FixKind, PartId};
use evy_contracts::runtime_names::RuntimeKind;

use super::fixes_state::{AfterHand, End, State, Target};
use super::local_file::Hold;
use super::{Core, Exit};
use crate::config::Component;
use crate::deps::{self, InstallHolds, Purpose};

/// The tools of `config/dependencies.json` that `part` runs from.
fn tools_of(part: PartId) -> Vec<&'static str> {
    let Ok(registry) = deps::registry() else {
        return Vec::new();
    };
    let tools = match part.as_agent() {
        Some(kind) => registry.run_by(kind),
        None if part == PartId::Ollama => (registry.chosen(Purpose::ModelServer))
            .map_or_else(|| Ok(Vec::new()), |server| registry.needed_first(server)),
        None => Ok(Vec::new()),
    };
    tools.unwrap_or_default()
}

impl Core {
    /// Whoever installs knows what waits for me before anything prepares. Called once, at the start.
    pub(super) fn keep_holds(&mut self) {
        let holds = self.folder.local.holds();
        for hold in &holds {
            if hold.update {
                self.tools.decline(&hold.tool, true);
            } else {
                for owner in self.holders(&hold.tool) {
                    owner.hold(&hold.tool, hold.why.clone());
                }
            }
        }
        // The file says what is held: it is written first.
        while let Some(mend) = self.fixes.find(|mend| {
            matches!(mend.end(), Some(End::Held { tool, .. })
                if !holds.iter().any(|hold| hold.tool == *tool))
        }) {
            mend.state = State::Ended(End::Told { because: None });
        }
    }

    /// Those who install `tool`, each with its own holds. None for what is no tool.
    fn holders(&self, tool: &str) -> Vec<InstallHolds> {
        let mut holders: Vec<InstallHolds> = (RuntimeKind::ALL.into_iter())
            .filter(|kind| tools_of(PartId::agent(*kind)).contains(&tool))
            .map(|kind| self.adapter(kind).install_holds())
            .collect();
        if tools_of(PartId::Ollama).contains(&tool) {
            holders.push(self.model.install_holds());
        }
        holders
    }

    /// The part that does not work while `held`, a tool or a part, is held.
    fn held_part(&self, held: &str) -> Option<PartId> {
        let itself = (PartId::ALL.into_iter()).find(|part| part.as_str() == held);
        let agents = [self.kind].into_iter().chain(RuntimeKind::ALL);
        let mut with_tools = agents.map(PartId::agent).chain([PartId::Ollama]);
        itself.or_else(|| with_tools.find(|part| tools_of(*part).contains(&held)))
    }

    /// Writes `hold` to `local.json`. Whether it is there: EVY stops when it cannot be written.
    fn save_hold(&mut self, hold: Hold) -> bool {
        let saved = self.folder.local.add_hold(hold);
        self.local_saved(saved)
    }

    fn forget_hold(&mut self, tool: &str, update: bool) -> bool {
        let saved = self.folder.local.remove_hold(tool, update);
        self.local_saved(saved)
    }

    fn local_saved(&mut self, saved: Result<()>) -> bool {
        let Err(error) = saved else {
            return true;
        };
        let failure = self.folder.local.failed(&error);
        self.end(Exit::Failed(failure));
        false
    }

    /// Keeps each password I did not enter, and has a message for all that is held.
    pub(super) fn note_holds(&mut self) {
        let mut holders = vec![self.model.install_holds()];
        holders.extend(RuntimeKind::ALL.map(|kind| self.adapter(kind).install_holds()));
        for (tool, why) in holders.iter().flat_map(InstallHolds::lasting) {
            let known = |hold: &Hold| hold.tool == tool && !hold.update;
            if self.folder.local.holds().iter().any(known) {
                continue;
            }
            let update = false;
            if !self.save_hold(Hold { tool, why, update }) {
                return;
            }
        }
        for Hold { tool, why, update } in self.folder.local.holds() {
            if update {
                self.show_held_update(&tool, why);
                continue;
            }
            let Some(part) = self.held_part(&tool) else {
                continue;
            };
            let holders = self.holders(&tool);
            if holders.iter().any(|holder| holder.reason(&tool).is_none()) {
                // It is there by now: whoever found it let go of it.
                self.let_free(part, &tool, &holders);
                continue;
            }
            let held = End::Held {
                kind: (!holders.is_empty()).then_some(FixKind::Install),
                tool,
                reason: why,
            };
            let target = Target::Part(part);
            match self.fixes.mend_mut(&target) {
                Some(mend) => {
                    if matches!(mend.end(), Some(End::Told { .. } | End::Ready(_))) {
                        mend.state = State::Ended(held);
                    }
                }
                None => self.add_mend(target, State::Ended(held)),
            }
        }
    }

    /// Nothing holds `tool` of `part` any more, which I did not need the button for.
    fn let_free(&mut self, part: PartId, tool: &str, holders: &[InstallHolds]) {
        for holder in holders {
            if let Some(reason) = holder.reason(tool) {
                holder.clear_hold(tool, reason.as_ref());
            }
        }
        if !self.forget_hold(tool, false) {
            return;
        }
        if let Some(mend) = self.fixes.mend_mut(&Target::Part(part)) {
            match &mut mend.state {
                state @ State::Ended(End::Held { .. }) => *state = State::Waiting,
                State::Stopping { then, .. } => *then = AfterHand::Again,
                _ => {}
            }
        }
    }

    /// Whether `part` failed because something of it waits for me. Then its work ends there.
    pub(super) fn meets_refusal(
        &mut self,
        target: &Target,
        part: PartId,
        kind: Option<FixKind>,
    ) -> bool {
        let refused = tools_of(part).into_iter().find_map(|tool| {
            let reasons = self.holders(tool).into_iter();
            let mut lasting = reasons.filter_map(|holder| holder.reason(tool)?);
            Some((tool, lasting.find(HoldReason::lasts)?))
        });
        let Some((tool, reason)) = refused else {
            return false;
        };
        let held = End::Held {
            tool: tool.to_owned(),
            reason,
            kind: kind.or(Some(FixKind::Install)),
        };
        self.set_state(target, State::Ended(held));
        true
    }

    /// Nothing more is done for `target` until I say so. It is written down first.
    pub(super) fn hold(
        &mut self,
        target: &Target,
        tool: &str,
        reason: HoldReason,
        kind: Option<FixKind>,
    ) {
        if !self.keep_hold(tool, &reason) {
            return;
        }
        let end = End::Held {
            tool: tool.to_owned(),
            reason,
            kind,
        };
        self.set_state(target, State::Ended(end));
    }

    /// Writes down that `tool` waits for me, and tells whoever installs it.
    pub(super) fn keep_hold(&mut self, tool: &str, reason: &HoldReason) -> bool {
        let hold = Hold {
            tool: tool.to_owned(),
            why: reason.clone(),
            update: false,
        };
        if !self.save_hold(hold) {
            return false;
        }
        for holder in self.holders(tool) {
            holder.hold(tool, reason.clone());
        }
        true
    }

    /// Lets `tool` go on, unless it is held for something else than `reason` by now.
    pub(super) fn clear_hold(&mut self, tool: &str, reason: &HoldReason) -> bool {
        let holders = self.holders(tool);
        let other = |holder: &InstallHolds| {
            let held = holder.reason(tool).flatten();
            held.is_some_and(|held| held != *reason)
        };
        if holders.iter().any(other) {
            let line = format!("{tool} waits for me for another reason by now");
            self.log.info(Component::Engine, line);
            return false;
        }
        for holder in &holders {
            holder.clear_hold(tool, Some(reason));
        }
        self.forget_hold(tool, false)
    }

    /// The update of `tool` needs my password. The version that is there stays, and EVY only asks again
    /// when I say so.
    pub(super) fn hold_update(&mut self, tool: &str, why: HoldReason) {
        let hold = Hold {
            tool: tool.to_owned(),
            why: why.clone(),
            update: true,
        };
        if self.save_hold(hold) {
            self.show_held_update(tool, why);
        }
    }

    fn show_held_update(&mut self, tool: &str, reason: HoldReason) {
        let target = Target::Update(tool.to_owned());
        if self.fixes.mend(&target).is_none() {
            let held = End::Held {
                tool: tool.to_owned(),
                reason,
                kind: None,
            };
            self.add_mend(target, State::Ended(held));
        }
    }

    /// Nothing holds the update of `tool` any more.
    pub(super) fn release_update(&mut self, tool: &str) {
        if self.forget_hold(tool, true) {
            self.tools.decline(tool, false);
            self.drop_mend(&Target::Update(tool.to_owned()));
        }
    }

    /// The installs of `part` need not wait any longer after a failed one.
    pub(super) fn end_waits(&self, part: PartId) {
        for tool in tools_of(part) {
            for holder in self.holders(tool) {
                for failure in [None, Some(&HoldReason::Network)] {
                    holder.clear_hold(tool, failure);
                }
            }
        }
    }
}
