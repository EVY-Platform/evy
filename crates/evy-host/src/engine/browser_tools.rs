//! The browser tools of the agent in use. An agent works without them, so what is wrong with their server
//! ([`crate::runtime::browser`]) never fails it: I am told, the next start tries again, and a server that
//! breaks while its agent runs is installed again. [`Core::tend_browser_server`] is called after every
//! input.
//!
//! A browser is only needed at the first call of one of them: that task pauses while EVY installs one.
//! Nothing here attaches to a browser.

use evy_contracts::Denial;
use evy_contracts::fill;
use evy_contracts::parts::{FixKind, PartId, REPAIR_TEXT, SubCheck};
use evy_contracts::runtime_names::RuntimeKind;
use tokio::sync::oneshot;

use super::approval::deny;
use super::browser_state::{BROWSER, BrowserCall, browser_target, server_target};
use super::facts::contract::{TOOL_FACTS, ToolRule};
use super::fixes::Wanted;
use super::fixes_state::{Applies, State};
use super::health_state::Subject;
use super::messages_state::Saying;
use super::turn_state::{FixRequest, PauseCause, TurnPhase};
use super::{Core, Runtime, TaskMsg};
use crate::config::Component;
use crate::deps;
use crate::runtime::browser::{BrowserTools, Off, server_tool};
use crate::tools::permissions::CheckReply;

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
        let found = matches!(
            browser,
            BrowserTools::On {
                installed: true,
                ..
            }
        );
        launched.browser = Some(browser);
        if found {
            self.works_after_all(&browser_target());
        }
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

    /// Tells the fixes how the browser server is by now. Called whenever something was found of the tools.
    pub(super) fn note_browser_server(&self) {
        let Some(tool) = self.browser_server() else {
            return;
        };
        let trouble = self.tools.entry(tool).program().is_none().then(|| {
            let failure = self.tools.look_failure(|its| its.name == server_tool());
            let not_there = &REPAIR_TEXT.fix.record.not_installed;
            failure.unwrap_or(not_there).to_owned()
        });
        self.browser.server_trouble.send_replace(trouble);
    }

    /// Its place among the tools.
    fn browser_server(&self) -> Option<usize> {
        let mut tools = self.tools.all().iter();
        tools.position(|tool| tool.name == server_tool())
    }

    /// Has a server that is gone from under a running agent installed again, and starts an agent again
    /// that went without one which is there by now. Both only while nothing else goes on.
    pub(super) fn tend_browser_server(&mut self) {
        let Some(tool) = self.browser_server() else {
            return;
        };
        let there = self.tools.entry(tool).program().is_some();
        if there {
            self.works_after_all(&server_target());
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

    /// The launch in use found no browser.
    fn found_no_browser(&self) -> bool {
        let browser = (self.launched.as_ref()).and_then(|launched| launched.browser.as_ref());
        matches!(
            browser,
            Some(BrowserTools::On {
                installed: false,
                ..
            })
        )
    }

    /// Looks for a browser once more, off the loop, before it answers a call of `tool` in `session` that
    /// needs one, on a launch that found none. Gives `reply` back when that is not so.
    pub(super) fn look_for_browser(
        &mut self,
        session: &str,
        tool: &str,
        reply: oneshot::Sender<CheckReply>,
    ) -> Option<oneshot::Sender<CheckReply>> {
        let needs_one = self.found_no_browser() && is_browser_tool(self.kind, tool);
        let need = self.fixes.handlers.need(BROWSER).filter(|_| needs_one);
        let (Some(need), Some(turn)) = (need, &self.turn) else {
            return Some(reply);
        };
        let need = need.need.clone();
        self.browser.asking.push(BrowserCall {
            generation: turn.generation,
            session: session.to_owned(),
            tool: tool.to_owned(),
            reply,
        });
        let wait = self.config.settings.tools().observe_wait;
        let look = async move {
            let looked = tokio::time::timeout(wait, need.check()).await;
            let there = looked.ok().map(|found| found.is_ok());
            TaskMsg::BrowserLooked { there }
        };
        self.spawn_task(look, |_| TaskMsg::BrowserLooked { there: None });
        None
    }

    /// Whether there is a browser by now. The task of the calls that waited for this pauses, until the
    /// agent runs with one, or ends where EVY has none to install.
    pub(super) fn on_browser_looked(&mut self, there: Option<bool>) {
        // A pause for the first answers the others.
        while let Some(call) = self.browser.asking.pop() {
            self.answer_browser_call(call, there);
        }
    }

    fn answer_browser_call(&mut self, call: BrowserCall, there: Option<bool>) {
        let BrowserCall {
            generation,
            session,
            tool,
            reply,
        } = call;
        if let Some(reason) = self.not_live(generation, &session) {
            return deny(reply, reason);
        }
        let Some(there) = there else {
            return deny(reply, Denial::Unavailable);
        };
        let install = (self.fixes.handlers).of(&browser_target(), FixKind::Install);
        if !there && let Some(Applies::TellMe(text)) = install.map(|install| self.applies(&install))
        {
            return self.refuse_and_stop(reply, &format!("{text}."), Denial::NoBrowser);
        }
        let cause = match self.request_fix(BROWSER) {
            Wanted::Waits(cause) => cause,
            Wanted::Refused(told) => {
                return self.refuse_and_stop(reply, &told, Denial::Unavailable);
            }
            Wanted::Nothing => PauseCause::Fix(FixRequest {
                tool: BROWSER.to_owned(),
                why: fill(
                    &REPAIR_TEXT.browser.there,
                    &[("agent", self.kind.display_name())],
                ),
            }),
        };
        self.refuse_and_pause(reply, &tool, cause);
    }

    /// The task is paused: a call of it that waits for a look counts as not started.
    pub(super) fn drop_browser_calls(&mut self) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let its = |call: &mut BrowserCall| call.generation == turn.generation;
        for call in self.browser.asking.extract_if(.., its) {
            turn.life.not_started.push(call.tool);
            deny(call.reply, Denial::Paused);
        }
    }

    /// There is a browser by now, for which the task was paused, and its agent found none: that starts
    /// again, and the task waits only for the agent from then on. Whether it does.
    pub(super) fn starts_for_browser(&mut self) -> bool {
        if !self.found_no_browser() {
            return false;
        }
        if let Some(turn) = self.turn.as_mut()
            && let TurnPhase::Paused { cause, .. } = &mut turn.phase
        {
            *cause = PauseCause::Part(PartId::agent(self.kind));
        }
        self.start_again_paused();
        true
    }
}
