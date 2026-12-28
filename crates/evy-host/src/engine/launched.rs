//! What EVY keeps of one launch for its hook: the sessions whose hook attached, the record of each
//! call it allowed, and a count of the tool calls of a turn. `hooks` acts on it.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use agent_client_protocol_schema::v1::ToolCallStatus;
use evy_contracts::runtime_names::{Ran, StreamFacts};
use serde_json::Value;

use super::facts;
use super::facts::contract::ToolRule;
use super::grants::NewGrant;
use crate::config::limits::ToolLimits;
use crate::deps::provider::Resolved;
use crate::runtime::browser::BrowserTools;

pub(super) fn has_ended(status: Option<ToolCallStatus>) -> bool {
    matches!(
        status,
        Some(ToolCallStatus::Completed | ToolCallStatus::Failed)
    )
}

/// The launch whose runtime is running or starting, as its hook sees it.
pub(super) struct Launched {
    /// Unique among launches: the route stamps this launch's requests with it.
    pub number: u64,
    /// What its file tools resolve paths against, pinned when it started.
    pub paths: Arc<facts::PathContext>,
    /// The native tools it turned on.
    pub enabled: BTreeSet<String>,
    /// What its runtime's stream and session open show.
    pub stream: &'static StreamFacts,
    /// The sessions loaded in this connection, each admitted by an open its hook attached for,
    /// oldest first. Bounded by `tools.max_attached_sessions`.
    pub sessions: Vec<Session>,
    /// The ACP open in flight.
    pub opening: Option<Opening>,
    /// The allowed calls whose report has not arrived, oldest first. Bounded by
    /// `tools.max_unreported_calls`.
    pub calls: Vec<Call>,
    pub limits: ToolLimits,
    /// What its runtime runs from, once the launch is up.
    pub programs: Vec<Resolved>,
    /// Its browser server, or why it has none; `None` until the launch is up.
    pub browser: Option<BrowserTools>,
    /// Its browser server was not there at some time since it is up.
    pub lacked_server: bool,
    /// The model its agent runs; `None` until the launch is up.
    pub model: Option<String>,
    /// My Google account, when its agent has one.
    pub account: Option<facts::listed::Account>,
}

impl Launched {
    fn session(&self, id: &str) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }

    pub(super) fn session_mut(&mut self, id: &str) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|s| s.id == id)
    }

    /// Whether `session` is loaded in this connection.
    pub(super) fn has_loaded(&self, session: &str) -> bool {
        self.session(session).is_some()
    }

    /// Whether an attach of `session` counts: for a session loaded in this connection, or for
    /// the open in flight when the route stamped it (`open`) after that open started.
    pub(super) fn attach(&mut self, session: &str, open: u64) -> bool {
        if self.has_loaded(session) {
            return true;
        }
        let max = self.limits.max_attached_sessions;
        match &mut self.opening {
            Some(opening)
                if open >= opening.attempt
                    && (opening.attached.len() < max || opening.attached.contains(session)) =>
            {
                opening.attached.insert(session.to_owned());
                true
            }
            _ => false,
        }
    }

    /// Whether a session open that died now means the hook did not load: no attach counted for
    /// it, on a runtime whose open dies without its hook.
    pub(super) fn open_died_without_hook(&self) -> bool {
        let attached = (self.opening.as_ref()).is_some_and(|open| !open.attached.is_empty());
        !attached && self.stream.open_dies_without_hook
    }

    /// The open in flight admits nothing any more.
    pub(super) fn abandon_open(&mut self) {
        self.opening = None;
    }

    /// Whether `session` is loaded in this connection, or now admitted because its hook
    /// attached for the open in flight (which then ends). The oldest session makes room.
    pub(super) fn admit(&mut self, session: &str) -> bool {
        if self.has_loaded(session) {
            return true;
        }
        if !(self.opening.as_ref()).is_some_and(|open| open.attached.contains(session)) {
            return false;
        }
        self.opening = None;
        if self.sessions.len() >= self.limits.max_attached_sessions {
            self.sessions.remove(0);
        }
        self.sessions.push(Session {
            id: session.to_owned(),
            pages: OpenPages::Known(facts::Pages::default()),
        });
        true
    }

    /// This connection stops counting `session` as loaded.
    pub(super) fn forget_session(&mut self, session: &str) {
        self.sessions.retain(|s| s.id != session);
    }

    /// Whether `session`'s call `tool_call_id` was allowed on this launch and has not been
    /// reported.
    pub(super) fn unreported(&self, session: &str, tool_call_id: &str) -> bool {
        (self.calls.iter()).any(|c| c.session == session && c.tool_call_id == tool_call_id)
    }

    /// The pages `session`'s browser has open, when they are known.
    pub(super) fn pages(&self, session: &str) -> Option<&facts::Pages> {
        match &self.session(session)?.pages {
            OpenPages::Known(pages) => Some(pages),
            OpenPages::Awaiting { .. } => None,
        }
    }

    /// A call with `rule` and `arguments` was allowed.
    pub(super) fn may_change(&mut self, rule: Option<&ToolRule>, arguments: &Value) {
        if let (Some(account), Some(ToolRule::Account(tool))) = (&mut self.account, rule) {
            facts::accounts::allowed(tool, account, arguments);
        }
    }

    /// What the report of a completed call with `rule` and `arguments` says of my Google account.
    /// `result` is the whole answer, as the hook wrapped it, when it came whole.
    pub(super) fn learn(
        &mut self,
        rule: Option<&ToolRule>,
        arguments: &Value,
        result: Option<&str>,
    ) {
        if let (Some(account), Some(ToolRule::Account(tool))) = (&mut self.account, rule) {
            let max = self.limits.max_listing_bytes;
            let result = result.filter(|result| result.len() <= max);
            let envelope = self.stream.result_envelope.as_ref();
            facts::accounts::completed(tool, account, arguments, result, envelope);
        }
    }

    /// How many bytes of the result of a call with `rule` EVY reads. A browser step's may list the open
    /// pages or say that the server cannot reach the browser yet; an answer of Google's may say what its
    /// ids stand for.
    pub(super) fn wanted_bytes(&self, rule: Option<&ToolRule>) -> usize {
        match rule {
            Some(ToolRule::Browser { .. }) => self.limits.max_result_bytes,
            Some(ToolRule::Account(tool)) if tool.lists.is_some() => self.limits.max_listing_bytes,
            _ => 0,
        }
    }

    /// The pages `session`'s browser has open, from the report of the listing `key`: believed
    /// only from the session's latest listing. A listing that is missing, cut or not a whole
    /// list leaves no page known.
    pub(super) fn receive_listing(&mut self, session: &str, key: &str, listing: Option<&str>) {
        let Some(session) = self
            .session_mut(session)
            .filter(|s| matches!(&s.pages, OpenPages::Awaiting { key: awaited } if awaited == key))
        else {
            return;
        };
        let pages = listing.and_then(facts::Pages::from_listing);
        session.pages = OpenPages::Known(pages.unwrap_or_default());
    }
}

/// One ACP open: the attempt the route's requests are compared with, and the sessions whose
/// hook attached for it (bounded by `tools.max_attached_sessions`).
///
/// Each open is an attempt of its own: an attach counts for the open in flight when the route
/// stamped it after that open started. An open that is abandoned or fails admits nothing.
pub(super) struct Opening {
    pub attempt: u64,
    pub attached: HashSet<String>,
}

/// A session loaded in this connection, and the pages its browser has open.
pub(super) struct Session {
    pub id: String,
    pub pages: OpenPages,
}

pub(super) enum OpenPages {
    Known(facts::Pages),
    /// The listing `key`, the latest allowed in the session, has not been reported: no page is
    /// known meanwhile, and only its report says which are open.
    Awaiting {
        key: String,
    },
}

/// One call this launch allowed, until its report. This record is all that accepts the report and
/// lets a runtime question of its own session and turn use the allow. While it waits, a check of
/// the same call id in the same session is refused, whatever the turn.
pub(super) struct Call {
    pub key: String,
    pub generation: u64,
    pub session: String,
    pub tool_call_id: String,
    /// `None` for one of EVY's own tools, which runs under its own rules.
    pub allowed: Option<Allowed>,
}

/// What EVY allowed a call of the runtime's own tools to do.
pub(super) struct Allowed {
    /// The operation's id in the store.
    pub recorded: String,
    /// Saved when the report proves the hook received the allow.
    pub staged: Vec<NewGrant>,
    pub rule: Option<&'static ToolRule>,
    pub state: CallState,
    /// What only the call's own turn uses: dropped when that turn ends.
    pub detail: Option<Detail>,
}

/// What a runtime question about an allowed call is compared with, to use its allow.
pub(super) struct Detail {
    pub tool: String,
    pub arguments: Value,
    /// The file a file tool acts on, as EVY checked it.
    pub target: Option<facts::Target>,
}

/// A call that the live turn allowed.
pub(super) struct TurnCall<'a> {
    pub id: &'a str,
    pub rule: Option<&'static ToolRule>,
    pub state: &'a mut CallState,
    pub detail: &'a Detail,
}

impl<'a> TurnCall<'a> {
    /// The command line, when it is a command.
    pub(super) fn command(&self) -> Option<&'a str> {
        facts::command(self.rule, &self.detail.arguments)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CallState {
    Running,
    /// A Google server's question about it is under way: EVY agreed to answer.
    Opened,
    /// EVY chose to allow it once, and has not sent that yet.
    Chosen,
    /// A runtime question used its allow.
    Questioned,
    /// The stream showed it end.
    Ended,
}

/// Each tool call id of a turn: the checks its hook asked for and the occurrences the stream
/// showed, counted one by one.
#[derive(Default)]
pub(super) struct ToolCalls(HashMap<String, Occurrences>);

#[derive(Default)]
struct Occurrences {
    /// Checks that reached the turn, refused ones included.
    checks: usize,
    /// Checks that were allowed (EVY's own tools included): one occurrence each.
    allows: usize,
    starts: usize,
    completed: usize,
    /// Occurrences that ended, completed or failed.
    ended: usize,
}

impl ToolCalls {
    /// Records a check of `id`; whether it is the first in this turn.
    pub(super) fn check(&mut self, id: &str) -> bool {
        let calls = self.0.entry(id.to_owned()).or_default();
        calls.checks += 1;
        calls.checks == 1
    }

    pub(super) fn allow(&mut self, id: &str) {
        self.0.entry(id.to_owned()).or_default().allows += 1;
    }

    /// Counts one stream event for `id`; whether it shows an occurrence no allow covers: one
    /// `ran` shows each occurrence.
    pub(super) fn saw(
        &mut self,
        ran: Ran,
        id: &str,
        started: bool,
        end: Option<ToolCallStatus>,
    ) -> bool {
        let calls = self.0.entry(id.to_owned()).or_default();
        calls.starts += usize::from(started);
        calls.ended += usize::from(has_ended(end));
        calls.completed += usize::from(end == Some(ToolCallStatus::Completed));
        match ran {
            Ran::Start => started && calls.starts > calls.allows,
            Ran::Completion => calls.completed > calls.allows,
        }
    }

    /// A call still open with more starts than checks, on a stream that hides the end of a
    /// call with an empty id, so only its start shows.
    pub(super) fn open_unchecked(&self) -> Option<&str> {
        (self.0.iter())
            .find(|(_, c)| c.starts > c.ended && c.starts > c.checks)
            .map(|(id, _)| id.as_str())
    }
}
