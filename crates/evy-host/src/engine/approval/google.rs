//! EVY's answer to what Google asks before it does something for somebody else's program: may EVY do this
//! once? EVY decided on the call already, so it says yes for a call that it allowed, once, and no to
//! every other question of these servers.
//!
//! How each runtime words the question is in `config/contracts/tool-facts.json`.

use evy_contracts::fill;

use super::reading::Intent;
use super::{Approvals, CheckedOp};
use crate::acp::{PermissionReply, PermissionRequest};
use crate::engine::Core;
use crate::engine::consent;
use crate::engine::facts::Shown;
use crate::engine::facts::contract::{Choice, TOOL_FACTS, google_server, google_servers};
use crate::engine::intent::coverage;
use crate::engine::launched::CallState;
use crate::engine::policy::Coverage;
use crate::runtime::profiles::pi_server_name;

impl Core {
    /// What of the step in `entry` my message of this turn asks for.
    pub(super) fn asked_of(&self, approvals: &Approvals, entry: &CheckedOp) -> Coverage {
        let (op, spent) = (&entry.op, &approvals.consumed);
        let Intent::Ready { text, candidates } = &approvals.intent else {
            return Coverage::none(op);
        };
        let account = (self.launched.as_ref()).and_then(|launched| launched.account.as_ref());
        match (&entry.shown, account) {
            (Shown::Google(step), Some(account)) => {
                let today = self.clock.today();
                consent::covers(candidates, text, op, (step, account), spent, today)
            }
            _ => coverage::match_intent(candidates, text, op, spent),
        }
    }
}

/// What becomes of a question of a Google server.
pub(super) enum Google {
    Answer(PermissionReply),
    /// About a call that EVY allowed, but with no answer known to allow it only once: mine to see.
    Unknown,
}

/// A question of a Google server, as a runtime words it.
enum Heard {
    /// Pi: `server` has something to ask.
    Opens(&'static str),
    /// Pi: perhaps one of the things asked. It names no server, so it may as well be a question of any
    /// other extension.
    MaybeField,
    /// Pi: the answer for `server`, to send or not. `once` says it is the one EVY chose.
    Review { server: &'static str, once: bool },
    /// Hermes: all of it.
    Whole(&'static str),
}

impl Heard {
    fn of(request: &PermissionRequest) -> Option<Heard> {
        let words = &TOOL_FACTS.server_questions;
        let raw = request.raw_input.as_ref()?;
        let starts = |text: &str, template: &str, name: fn(&str) -> String| {
            google_servers()
                .find(|server| text.starts_with(&fill(template, &[("server", &name(server))])))
        };
        let steps = &words.in_steps;
        if raw["method"] == "select" {
            let title = raw["title"].as_str()?;
            if let Some(server) = starts(title, &steps.opens, pi_server_name) {
                return Some(Heard::Opens(server));
            }
            let Some(server) = starts(title, &steps.review, pi_server_name) else {
                return Some(Heard::MaybeField);
            };
            let chosen = fill(&steps.reviewed, &[("value", &words.allow_once.value)]);
            let once = title.ends_with(&chosen);
            return Some(Heard::Review { server, once });
        }
        let question = raw["question"].as_str()?;
        starts(question, &words.at_once.opens, str::to_owned).map(Heard::Whole)
    }
}

/// The option of `request` that is `choice`, by its value or its label, or with both.
fn offered(request: &PermissionRequest, choice: &Choice) -> Option<PermissionReply> {
    let template = &TOOL_FACTS.server_questions.in_steps.choice;
    let valued = fill(template, &[("label", ""), ("value", &choice.value)]);
    let is = |name: &str| name == choice.value || name == choice.label || name.ends_with(&valued);
    let option = request.options.iter().find(|option| is(&option.name))?;
    Some(PermissionReply::Selected(option.id.clone()))
}

/// The value of `choice`, when `request` wants it written and names it. Google's own message comes before
/// the choices and may hold anything, so only the last list counts.
///
/// WORKAROUND(docs/upstream/hermes-mcp-questions.md): Hermes offers at most four choices, and names more
/// than that only in the text.
fn written(request: &PermissionRequest, choice: &Choice) -> Option<PermissionReply> {
    let words = &TOOL_FACTS.server_questions.at_once;
    let question = (request.raw_input.as_ref()?)["question"].as_str()?;
    let (_, list) = question.rsplit_once(&words.choices.from)?;
    let (list, _) = list.split_once(&words.choices.to)?;
    let named = (list.split(&words.choices.between))
        .any(|name| name == choice.label || name == choice.value);
    (request.takes_text() && named).then(|| PermissionReply::Text(choice.value.clone()))
}

fn known(request: &PermissionRequest, choice: &Choice) -> Option<PermissionReply> {
    offered(request, choice).or_else(|| written(request, choice))
}

fn named(request: &PermissionRequest, name: &str) -> PermissionReply {
    (request.options.iter().find(|option| option.name == name)).map_or_else(
        || request.refusal(),
        |o| PermissionReply::Selected(o.id.clone()),
    )
}

impl Core {
    /// What becomes of `request` if a Google server asks it; `None` for any other question.
    pub(super) fn google_question(&mut self, request: &PermissionRequest) -> Option<Google> {
        let words = &TOOL_FACTS.server_questions;
        let steps = &words.in_steps;
        let once = known(request, &words.allow_once);
        let refused = || known(request, &words.refuse).unwrap_or_else(|| request.refusal());
        let answer = match Heard::of(request)? {
            Heard::Opens(server) => {
                let ours = self.asked_about(Some(server), CallState::Running, CallState::Opened);
                named(request, if ours { &steps.go_on } else { &steps.decline })
            }
            // Without a question of Google's under way it is another's.
            Heard::MaybeField => {
                let (opened, chosen) = (CallState::Opened, CallState::Chosen);
                if let Some(once) = once {
                    if !self.asked_about(None, opened, chosen) {
                        return None;
                    }
                    once
                } else {
                    // Whatever else is asked there, EVY cannot answer it.
                    let ours = self.asked_about(None, opened, CallState::Questioned)
                        || self.asked_about(None, chosen, CallState::Questioned);
                    return ours.then_some(Google::Unknown);
                }
            }
            Heard::Review { server, once } => {
                let ours = self.asked_about(Some(server), CallState::Chosen, CallState::Questioned);
                let submits = ours && once;
                named(
                    request,
                    if submits {
                        &steps.submit
                    } else {
                        &steps.decline
                    },
                )
            }
            Heard::Whole(server) => {
                if !self.asked_about(Some(server), CallState::Running, CallState::Questioned) {
                    refused()
                } else if let Some(once) = once {
                    once
                } else {
                    return Some(Google::Unknown);
                }
            }
        };
        Some(Google::Answer(answer))
    }

    /// Whether a call that EVY allowed in this turn, of `server` if that is known, runs and is at `from`.
    /// It is then at `to`.
    ///
    /// WORKAROUND(docs/upstream/hermes-mcp-questions.md): neither runtime says which call a question is
    /// about (for Pi, see docs/upstream/pi-mcp-adapter.md). When two of a server's calls run, a question
    /// takes the first that has had none. That can take the one for the other, and still no step runs that
    /// EVY did not allow: only calls it allowed reach Google, Google ties an answer to the arguments of
    /// the call it asked about, and there are never more answers than calls.
    fn asked_about(&mut self, server: Option<&str>, from: CallState, to: CallState) -> bool {
        let found = self.turn_calls().find(|(_, state, _, detail)| {
            let of = google_server(&detail.tool);
            **state == from && of.is_some() && (server.is_none() || of == server)
        });
        found.map(|(_, state, ..)| *state = to).is_some()
    }
}
