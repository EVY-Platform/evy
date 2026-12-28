//! What the facts say of the tools in the owner's Google account, how the owner's words name people,
//! and how Google's own questions read once an agent has worded them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use anyhow::{Result, ensure};
use evy_contracts::runtime_names::mcp_tool_name;
use serde::Deserialize;

use crate::config::google::GOOGLE;
use crate::engine::policy::table::{EffectKind, PERMISSIONS};

evy_contracts::wire_enum! {
    /// One line of what a question shows of a step in an account, in the order it is shown.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub(crate) enum Line {
        To => "to",
        Cc => "cc",
        Bcc => "bcc",
        Email => "email",
        Answers => "answers",
        Subject => "subject",
        Message => "message",
        Formatted => "formatted",
        Add => "add",
        Remove => "remove",
        Calendar => "calendar",
        Event => "event",
        Series => "series",
        Title => "title",
        Start => "start",
        End => "end",
        Zone => "zone",
        Repeats => "repeats",
        Location => "location",
        Description => "description",
        Meeting => "meeting",
        Organizer => "organizer",
        Guests => "guests",
        Invited => "invited",
        Uninvited => "uninvited",
        Answer => "answer",
        Comment => "comment",
        Emailed => "emailed",
    }
}

/// The tools of Google's servers, which the agents have while an account is connected.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccountRules {
    /// What Google calls the owner's own calendar, beside its address.
    pub main_calendar: String,
    /// A change of these labels would delete an email by another way.
    pub refused_labels: Vec<String>,
    /// What may be said of a guest beside the address. Nothing else is shown, so nothing else passes.
    pub attendee: Vec<String>,
    /// By a tool's nature: the words that say what kind of thing it touches, and not which one.
    pub kinds: BTreeMap<String, BTreeSet<String>>,
    /// A verb that asks for an email asks for a step in the calendar when one of these is said, and no
    /// word for an email.
    pub invitations: BTreeSet<String>,
}

/// One tool of an account.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccountTool {
    /// What it touches, as a decision table resource.
    pub nature: String,
    pub effect: EffectKind,
    /// The verbs of a request of mine that mean this step.
    pub asked_by: Vec<String>,
    /// Verbs that forbid it when I say not to, beside those. The model that reads my message may use any
    /// word for what I forbid.
    #[serde(default)]
    pub forbidden_by: Vec<String>,
    /// What its result lists.
    pub lists: Option<Listing>,
    /// Every argument it takes. A step with any other is refused.
    pub arguments: BTreeMap<String, Argument>,
}

/// What a result of Google's holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Listing {
    Threads,
    Thread,
    Events,
    /// The event it made or changed.
    Event,
}

/// What kind of thing an id stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum IdOf {
    Thread,
    Message,
    Event,
}

/// What an argument of an account's tool means.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Argument {
    /// It changes nothing I would be asked about.
    Routine,
    /// EVY cannot tell what it would do: a step that sets it is refused.
    Unbound,
    /// The calendar the step is on.
    Calendar,
    /// Text I am shown.
    Shows(Line),
    /// Addresses the step reaches.
    Reaches(Line),
    /// The id of what the step is about.
    ActsOn(IdOf),
    /// The id of what an email answers.
    Answers(IdOf),
    /// Labels of an email.
    Labels(Line),
    /// Only these values pass.
    OneOf(Vec<String>),
    /// My answer: the words of mine that ask for each value.
    Answer(BTreeMap<String, Vec<String>>),
}

/// How the owner names a day in a request.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DateWords {
    pub today: BTreeSet<String>,
    pub tomorrow: String,
    /// Before a weekday, it may be the one of this week or of the week after.
    pub next: String,
    /// From Monday.
    pub weekdays: [String; 7],
    /// From January, each with its short forms.
    pub months: [BTreeSet<String>; 12],
    /// Between a number and its month.
    pub of: String,
    /// The ends of a number: "5th".
    pub ordinals: Vec<String>,
    /// The day after one of these is not the one that is meant, or not the only one.
    pub unclear_after: BTreeSet<String>,
}

impl DateWords {
    /// Whether a day begins with `word`, whatever comes after it.
    pub(crate) fn begin_with(&self, word: &str) -> bool {
        self.today.contains(word)
            || self.tomorrow == word
            || self.next == word
            || self.weekdays.iter().any(|day| day == word)
    }
}

/// How the owner names people in a request.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PeopleWords {
    /// By a tool's nature: the words a person comes after.
    pub introduce: BTreeMap<String, BTreeSet<String>>,
    /// Verbs a person comes after.
    pub take_a_person: BTreeSet<String>,
    /// Verbs a person or a thing comes after: a thing, when a person is introduced beside it.
    pub take_a_thing_too: BTreeSet<String>,
    /// By a tool's nature and the verb of a request: more words a person then comes after.
    pub introduce_for: BTreeMap<String, BTreeMap<String, BTreeSet<String>>>,
    /// No name of a person.
    pub anybody: BTreeSet<String>,
    /// Right after a name it begins what that person is to do: "ask Ana to call Ben".
    pub infinitive: String,
    /// Another person follows.
    pub join: BTreeSet<String>,
    /// What of somebody's I may mean that person by: "Ana's email".
    pub belongings: BTreeSet<String>,
    /// A thing follows, and no person.
    pub determiners: BTreeSet<String>,
    /// The name is over, and so it is with a day.
    pub end: BTreeSet<String>,
    /// Right after a name, and after what the named person gets, it begins what to say: "tell Ana that".
    pub clause: String,
    /// They come before a person only until somebody is named and something else follows. After that they
    /// are part of what to say.
    pub once: BTreeSet<String>,
    /// What follows is what to say, or nobody to reach.
    pub then_the_text: BTreeSet<String>,
}

/// How a question of a Google server reads once an agent has worded it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ServerQuestions {
    pub allow_once: Choice,
    pub refuse: Choice,
    /// Pi's MCP adapter: three questions, one after another.
    pub in_steps: InSteps,
    /// Hermes: one.
    pub at_once: AtOnce,
}

/// One of the answers Google takes.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Choice {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InSteps {
    /// How the first starts, with `{server}`, and how EVY goes on.
    pub opens: String,
    pub go_on: String,
    /// How a choice reads that has a label, with `{label}` and `{value}`.
    pub choice: String,
    /// How the last starts, with `{server}`, and how it ends, with the `{value}` that was chosen.
    pub review: String,
    pub reviewed: String,
    pub submit: String,
    pub decline: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AtOnce {
    /// How it starts, with `{server}`.
    pub opens: String,
    /// Where the text names the choices, when they are too many for Hermes to offer.
    pub choices: Named,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Named {
    pub from: String,
    pub between: String,
    pub to: String,
}

/// By the name an agent calls it by: the server of each tool of Google's.
static SERVERS: LazyLock<BTreeMap<String, &'static str>> = LazyLock::new(|| {
    let tools = |(name, server): (&'static String, &'static crate::config::google::Server)| {
        (server.tools.iter()).map(move |tool| (mcp_tool_name(name, tool), name.as_str()))
    };
    GOOGLE.servers.iter().flat_map(tools).collect()
});

/// The names the agents call Google's tools by.
pub(crate) fn google_tools() -> impl Iterator<Item = &'static String> {
    SERVERS.keys()
}

pub(crate) fn google_servers() -> impl Iterator<Item = &'static str> {
    GOOGLE.servers.keys().map(String::as_str)
}

/// The server of Google's that has `tool`.
pub(crate) fn google_server(tool: &str) -> Option<&'static str> {
    SERVERS.get(tool).copied()
}

impl AccountRules {
    pub(super) fn validate(
        &self,
        tools: &BTreeMap<&String, &AccountTool>,
        people: &PeopleWords,
    ) -> Result<()> {
        ensure!(
            tools.keys().copied().eq(SERVERS.keys()),
            "google_rules must name exactly the tools of config/google.json"
        );
        let verbs = &PERMISSIONS.intent.operations;
        for (name, tool) in tools {
            let nature = &tool.nature;
            ensure!(
                PERMISSIONS.resources.contains_key(nature)
                    && self.kinds.contains_key(nature)
                    && people.introduce.contains_key(nature),
                "{name}: {nature} is not a resource with words of its own"
            );
            let known = (tool.asked_by.iter()).all(|verb| verbs.contains_key(verb));
            ensure!(known && !tool.asked_by.is_empty(), "{name}: unknown verb");
            let reads = tool.effect == EffectKind::Read;
            let fits = |lists| reads != matches!(lists, Listing::Event);
            ensure!(tool.lists.is_none_or(fits), "{name} lists and changes");
            let reaches = |argument: &Argument| matches!(argument, Argument::Reaches(_));
            ensure!(
                !(reads && tool.arguments.values().any(reaches)),
                "{name} only reads and reaches somebody"
            );
        }
        Ok(())
    }
}
