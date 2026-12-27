//! What of a fix waits for me: a fix I stopped, and a password I did not enter.
//!
//! Each is written to `local.json` before anything else happens, and every [`InstallHolds`] of the tool
//! has it too, so nothing installs it. It ends with the button of its message ([`Core::answer_fix`]), or
//! when its part works after all.

use anyhow::Result;
use evy_contracts::installs::ToolAction;
use evy_contracts::messages::HoldReason;
use evy_contracts::parts::{FixKind, PartId};
use evy_contracts::runtime_names::RuntimeKind;

use super::browser_state::server_target;
use super::fixes_state::{End, FixHandler, Mend, State, Target};
use super::local_file::Hold;
use super::{Core, Exit};
use crate::config::Component;
use crate::deps::{self, InstallHolds, Purpose};
use crate::runtime::browser::server_tool;

/// What each part that is no agent runs from.
const RUNS_FROM: [(PartId, Purpose); 2] = [
    (PartId::Ollama, Purpose::ModelServer),
    (PartId::Classifier, Purpose::StepChecker),
];

/// The tools of `config/dependencies.json` that `part` runs from.
fn tools_of(part: PartId) -> Vec<&'static str> {
    let Ok(registry) = deps::registry() else {
        return Vec::new();
    };
    if let Some(kind) = part.as_agent() {
        return registry.agent_tools(kind).unwrap_or_default();
    }
    let its = RUNS_FROM.iter().find(|(of, _)| *of == part);
    let tool = its.and_then(|(_, purpose)| registry.chosen(*purpose));
    tool.map_or_default(|tool| registry.needed_first(tool).unwrap_or_default())
}

/// What the browser tools need, in the order it is installed.
fn browser_tools() -> Vec<&'static str> {
    let registry = deps::registry().ok();
    let needed = registry.and_then(|registry| registry.needed_first(server_tool()).ok());
    needed.unwrap_or_default()
}

/// The preparation of the agent `kind` installs `tool`, for itself or for the browser tools.
fn runs_from(kind: RuntimeKind, tool: &str) -> bool {
    let tools = deps::registry().and_then(|registry| registry.run_by(kind));
    tools.is_ok_and(|tools| tools.contains(&tool))
}

impl Core {
    /// Whoever installs knows what waits for me before anything prepares. Called once, at the start.
    pub(super) fn keep_holds(&mut self) {
        let holds = self.folder.local.holds();
        for hold in holds.iter().filter(|hold| !hold.update) {
            for holder in self.holders(&hold.tool) {
                holder.hold(&hold.tool, hold.why.clone());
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

    /// Those who install `tool` by themselves, each with its own holds. What only a fix or the start of the
    /// classifier installs has none: both read `local.json`.
    fn holders(&self, tool: &str) -> Vec<InstallHolds> {
        let mut holders: Vec<InstallHolds> = (RuntimeKind::ALL.into_iter())
            .filter(|kind| runs_from(*kind, tool))
            .map(|kind| self.adapter(kind).install_holds())
            .collect();
        if tools_of(PartId::Ollama).contains(&tool) {
            holders.push(self.model.install_holds());
        }
        holders
    }

    /// What cannot be fixed while `held`, a tool or a part, is held.
    fn held_target(&self, held: &str) -> Option<Target> {
        let itself = (PartId::ALL.into_iter()).find(|part| part.as_str() == held);
        let runs = |part: &PartId| tools_of(*part).contains(&held);
        let others = RUNS_FROM.iter().map(|(part, _)| *part);
        let mut others = RuntimeKind::ALL
            .map(PartId::agent)
            .into_iter()
            .chain(others);
        let in_use = Some(PartId::agent(self.kind)).filter(runs);
        let browser = || browser_tools().contains(&held).then(server_target);
        (itself.map(Target::Part))
            .or_else(|| self.fixes.handlers.need_of(held))
            .or_else(|| in_use.map(Target::Part))
            .or_else(browser)
            .or_else(|| others.find(runs).map(Target::Part))
    }

    /// What of `target` waits for me: a tool it is fixed with, or itself.
    pub(super) fn hold_of(&self, target: &Target) -> Option<Hold> {
        let itself = target.subject();
        let mut names = vec![itself.as_str()];
        match target {
            Target::Part(part) => names.extend(tools_of(*part)),
            Target::Tool(_) if *target == server_target() => names.extend(browser_tools()),
            Target::Tool(tool) => {
                let need = self.fixes.handlers.need(tool);
                if let Some(FixHandler::Tool(installs)) = need.map(|need| &need.handler) {
                    names.push(installs);
                }
            }
            Target::Update(_) => return None,
        }
        let mut holds = self.folder.local.holds().into_iter();
        holds.find(|hold| !hold.update && names.contains(&hold.tool.as_str()))
    }

    /// The end of the work on `target`, which waits for me. `kind`: the fix that goes on when I say so.
    fn held(&self, target: &Target, hold: Hold, kind: Option<FixKind>) -> State {
        let installs = || match target {
            Target::Tool(tool) => self.fixes.handlers.need(tool).map(|need| need.kind),
            _ => (self.fixes.handlers.installs(target, &hold.tool))
                .or_else(|| (!self.holders(&hold.tool).is_empty()).then_some(FixKind::Install)),
        };
        State::Ended(End::Held {
            kind: kind.or_else(installs),
            tool: hold.tool.clone(),
            reason: hold.why,
        })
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
        for hold in self.folder.local.holds() {
            if hold.update {
                self.show_held_update(&hold.tool, hold.why);
                continue;
            }
            if self.fixes.mends().any(|mend| mend.tells_of(&hold.tool)) {
                continue;
            }
            let Some(target) = self.held_target(&hold.tool) else {
                continue;
            };
            if matches!(target, Target::Part(part) if self.is_out_of_use(part)) {
                continue;
            }
            let held = self.held(&target, hold, None);
            match self.fixes.mend(&target).map(Mend::end) {
                None => self.add_mend(target, held),
                Some(Some(End::Told { .. } | End::Ready(_))) => self.set_state(&target, held),
                Some(_) => {}
            }
        }
    }

    /// `part` is not required now. My decision about an agent stands while the other is in use too, so
    /// only a part that is no agent is out of use: what I said of it is told again when it is required.
    pub(super) fn is_out_of_use(&self, part: PartId) -> bool {
        part.as_agent().is_none() && self.part_now(part).is_none()
    }

    /// Whether something of `target` waits for me. Then the work on it ends there.
    pub(super) fn meets_refusal(&mut self, target: &Target, kind: Option<FixKind>) -> bool {
        let Some(hold) = self.hold_of(target) else {
            return false;
        };
        let held = self.held(target, hold, kind);
        self.set_state(target, held);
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

    /// I ask for `action` on `tool`. An install is also my consent to what I had stopped or not allowed.
    pub(super) fn ask_change(&mut self, tool: &str, action: ToolAction) {
        if action == ToolAction::Install {
            let holds = self.folder.local.holds().into_iter();
            for hold in holds.filter(|hold| hold.tool == tool && !hold.update) {
                self.clear_hold(tool, &hold.why);
            }
        }
        self.tools.ask(tool, action);
    }

    /// I installed `tool` myself: what waited for it is looked at again.
    pub(super) fn look_at_held(&mut self, tool: &str) {
        let waits =
            |mend: &&Mend| matches!(mend.end(), Some(End::Held { tool: held, .. }) if held == tool);
        let waiting = self.fixes.mends().filter(waits);
        let targets: Vec<Target> = waiting.map(|mend| mend.target.clone()).collect();
        for target in targets {
            let state = match target {
                Target::Part(part) => State::judging(None, None, self.prove(part)),
                Target::Tool(_) => State::Waiting,
                Target::Update(_) => continue,
            };
            self.set_state(&target, state);
        }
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
