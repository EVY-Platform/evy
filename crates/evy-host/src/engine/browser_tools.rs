//! The browser tools of the agent in use. An agent works without them, so what is wrong with their server
//! ([`crate::runtime::browser`]) never fails it: I am told, the next start tries again, and a server that
//! breaks while its agent runs is installed again.
//!
//! [`Core::tend_browser_server`] is called after every input.

use evy_contracts::fill;
use evy_contracts::parts::{REPAIR_TEXT, SubCheck};
use evy_contracts::runtime_names::RuntimeKind;

use super::facts::contract::{TOOL_FACTS, ToolRule};
use super::fixes_state::{End, Mend, State, Target};
use super::health_state::Subject;
use super::messages_state::Saying;
use super::{Core, Runtime};
use crate::config::Component;
use crate::deps;
use crate::runtime::browser::{BrowserTools, Off, server_tool};

/// The browser server, for the fixes.
pub(super) fn server_target() -> Target {
    Target::Tool(server_tool().to_owned())
}

fn is_browser_tool(kind: RuntimeKind, tool: &str) -> bool {
    matches!(TOOL_FACTS.rule(kind, tool), Some(ToolRule::Browser { .. }))
}

impl Core {
    /// Why the launch in use has no browser tools. `None`: it has them, or is not up yet.
    fn browser_off(&self) -> Option<&Off> {
        self.launched.as_ref()?.browser.as_ref()?.off()
    }

    /// The launch that is up now has `browser`.
    pub(super) fn note_browser(&mut self, browser: BrowserTools) {
        let kind = self.kind;
        let Some(launched) = self.launched.as_mut() else {
            return;
        };
        let off = browser.off().cloned();
        launched.browser = Some(browser);
        let Some(off) = off else {
            self.browser.told_off = None;
            return;
        };
        let values = [("reason", &*off.reason), ("agent", kind.display_name())];
        let text = fill(&REPAIR_TEXT.browser.off, &values);
        self.log
            .warn(Component::Engine, format!("{text} ({})", off.details));
        // What waits for me has a message of its own, with its button.
        let held = self.hold_of(&server_target()).is_some();
        if !held && self.browser.told_off.as_ref() != Some(&off.reason) {
            self.browser.told_off = Some(off.reason);
            self.say(Saying {
                details: Some(off.details),
                ..Saying::news(server_tool().to_owned(), text)
            });
        }
    }

    /// `tool` is a browser tool, and the launch in use has none.
    pub(super) fn lacks_browser_tools(&self, tool: &str) -> bool {
        self.browser_off().is_some() && is_browser_tool(self.kind, tool)
    }

    /// The row of the agent `kind` that says why it has no browser tools.
    pub(super) fn browser_row(&self, kind: RuntimeKind) -> Option<SubCheck> {
        let off = self.browser_off().filter(|_| kind == self.kind)?;
        Some(SubCheck {
            name: deps::registry().ok()?.label(server_tool()).ok()?.to_owned(),
            failure: Some(off.reason.clone()),
        })
    }

    /// Tells the fixes how the browser server is by now.
    pub(super) fn note_browser_server(&self) {
        let Some(tool) = self.browser_server() else {
            return;
        };
        let trouble = self.tools.entry(tool).program().is_none().then(|| {
            let failure = self.tools.look_failure(|its| its.name == server_tool());
            let not_there = &REPAIR_TEXT.fix.record.not_installed;
            failure.unwrap_or(not_there).to_owned()
        });
        self.browser.set_server_trouble(trouble);
    }

    /// Its place among the tools.
    fn browser_server(&self) -> Option<usize> {
        let mut tools = self.tools.all().iter();
        tools.position(|tool| tool.name == server_tool())
    }

    /// Has a server that is gone from under a running agent installed again, and starts an agent again
    /// that went without one which is there by now. Both only while nothing else goes on.
    pub(super) fn tend_browser_server(&mut self) {
        self.note_browser_server();
        let Some(tool) = self.browser_server() else {
            return;
        };
        let there = self.tools.entry(tool).program().is_some();
        if there {
            self.end_mend_of_server();
        }
        let missed = self.look_missed_server();
        let Some(launched) = self.launched.as_mut() else {
            return;
        };
        let Some(browser) = &launched.browser else {
            return;
        };
        let has_tools = browser.server().is_some();
        if missed && !launched.lacked_server {
            // Another copy may be there.
            self.tools.ask_look();
        }
        launched.lacked_server |= missed || !there && self.tools.looked();
        let lacked = launched.lacked_server;
        let runs = matches!(self.runtime, Runtime::Running(_));
        if !lacked || !runs || !self.quiet() || self.tools.is_look_due() {
            return;
        }
        if there {
            let line = "browser support is there again: the agent starts again to use it";
            self.log.info(Component::Engine, line);
            return self.restart_runtime();
        }
        let target = server_target();
        let judged = self.tools.entry(tool).pending().is_none();
        let known = self.fixes.mend(&target).is_some() || self.hold_of(&target).is_some();
        if has_tools && judged && !known {
            self.add_mend(target, State::Waiting);
        }
    }

    /// The last look at the agent in use did not find the server its launch has.
    fn look_missed_server(&self) -> bool {
        let look = (self.launched.as_ref())
            .and_then(|launched| self.health.of(&Subject::Agent(launched.number)));
        let label = deps::registry().and_then(|registry| registry.label(server_tool()));
        let is_it = |row: &SubCheck| label.as_ref().is_ok_and(|label| row.name == *label);
        look.is_some_and(|look| {
            let mut rows = look.sub_checks.iter();
            rows.any(|row| is_it(row) && row.failure.is_some())
        })
    }

    /// The server works, whoever brought it: nothing of it waits for me any more.
    fn end_mend_of_server(&mut self) {
        let target = server_target();
        let Some(end) = self.fixes.mend(&target).and_then(Mend::end).cloned() else {
            return;
        };
        if end.works() {
            return;
        }
        if let End::Held { tool, reason, .. } = end
            && !self.clear_hold(&tool, &reason)
        {
            return;
        }
        self.set_state(&target, State::Ended(End::Ready(None)));
    }
}
