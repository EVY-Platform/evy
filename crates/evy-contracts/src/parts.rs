//! The parts EVY needs before anything goes out to an agent, how each is doing, and what holds the
//! work back. `config/parts.json` lists them.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

use crate::runtime_names::RuntimeKind;
use crate::{fill, load};

/// `config/contracts/repair-text.json`.
pub static REPAIR_TEXT: LazyLock<RepairText> = LazyLock::new(|| {
    let json = include_str!("../../../config/contracts/repair-text.json");
    load(("config/contracts/repair-text.json", json), |_| Ok(()))
});

/// What EVY tells me of its parts.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairText {
    pub reasons: Reasons,
    pub classifier: ClassifierTexts,
    pub steps: Steps,
    pub status_line: StatusLine,
    pub list: PartList,
    pub states: States,
    pub messages: MessageTexts,
    pub fix: FixTexts,
    pub first_start: FirstStartTexts,
    pub browser: BrowserTexts,
    pub stand_in: StandInTexts,
    pub unchecked: Unchecked,
    pub paused: PausedTexts,
    pub resume_prompt: ResumePrompt,
    pub waiting: WaitingTexts,
    pub no_switch: NoSwitch,
    pub model: ModelTexts,
    pub not_taken: NotTaken,
    pub missed_run: MissedRunTexts,
}

/// What EVY says of the browser tools, which no part needs.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserTexts {
    /// They are off, for `{reason}`, until `{agent}` starts again.
    pub off: String,
    /// There is no browser. EVY installs one.
    pub missing: String,
    /// A browser came after `{agent}` started, so a task waits until that starts again.
    pub there: String,
}

/// What EVY says of a part it fixes. `{name}` is the part, and `{trouble}` what is wrong with each part of
/// the message, without the last full stop.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixTexts {
    pub working: String,
    pub kinds: KindTexts,
    /// While a check says whether it works.
    pub checking: KindText,
    /// `{doing}`, from a [`KindText`].
    pub going_on: String,
    /// `{doing}`, and the `{step}` its work tells of.
    pub step: String,
    pub stopping: String,
    /// `{left}`: what has not ended yet.
    pub still_running: String,
    /// The label of the button that stops it.
    pub stop: String,
    /// `{did}`, from a [`KindText`].
    pub fixed: String,
    /// It works, and EVY did nothing for it.
    pub works_again: String,
    /// EVY runs on the other `{agent}`.
    pub on_other_agent: String,
    /// Neither agent works. `{other}` is what is wrong with the other one.
    pub no_agent: String,
    pub told: String,
    /// The model works, and `{doing}` took `{took}` seconds, longer than `{limit}`.
    pub too_slow: String,
    /// A model on another computer does not work, for `{reason}`.
    pub elsewhere: String,
    /// Goes on from `told`: all that was done, as `{tried}`.
    pub tried: String,
    /// The label of the button that starts the list again.
    pub try_again: String,
    /// The label of the button that opens the form of the address and the model.
    pub change_model: String,
    pub held: HeldTexts,
    /// The update of a tool that works, and needs my password.
    pub update_closed: String,
    /// The same, with the `{command}` I can run.
    pub update_unavailable: String,
    pub record: FixRecordTexts,
}

/// What EVY says on a computer it is new to.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirstStartTexts {
    /// `{what}`: the purposes of all that is missing.
    pub installing: String,
    pub ready: String,
    /// EVY's model, as one of the `{names}`.
    pub model: String,
    /// What the missing `{names}` are for, by what needs them.
    server: String,
    agent: String,
    step_checker: String,
    names: ListTexts,
    pub what: ListTexts,
}

/// What stands between the items of a list, and before its last one.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListTexts {
    between: String,
    last: String,
}

impl FirstStartTexts {
    /// The missing `names` of `part`, with what they are for.
    pub fn purpose(&self, part: PartId, names: &[String]) -> String {
        let names = self.names.of(names);
        let text = match part {
            PartId::Ollama => &self.server,
            PartId::Pi | PartId::Hermes => &self.agent,
            PartId::Classifier => &self.step_checker,
            _ => return names,
        };
        fill(text, &[("names", &names)])
    }
}

impl ListTexts {
    /// `items` as one phrase.
    pub fn of(&self, items: &[String]) -> String {
        match items.split_last() {
            Some((last, rest)) if !rest.is_empty() => {
                [&*rest.join(&self.between), last].join(&self.last)
            }
            _ => items.concat(),
        }
    }
}

/// A [`KindText`] for each [`FixKind`] that does something.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KindTexts {
    install: KindText,
    reinstall: KindText,
    put_back: KindText,
    start_again: KindText,
    download_again: KindText,
    other_agent: KindText,
    /// What a model has for `install` and `download_again`.
    download: KindText,
    set_up_again: KindText,
}

/// What a fix is called while it runs, after it, and when I stopped it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KindText {
    pub doing: String,
    pub did: String,
    pub stopped: String,
}

impl FixTexts {
    /// [`Self::of`], for a fix of `part`: a model is downloaded, not installed, and one that is not EVY's is
    /// not downloaded again.
    pub fn of_part(&self, part: PartId, kind: FixKind) -> &KindText {
        match (part, kind) {
            (PartId::LocalModel, FixKind::Install) => &self.kinds.download,
            (PartId::LocalModel, FixKind::DownloadAgain) => &self.kinds.set_up_again,
            _ => self.of(kind),
        }
    }

    /// The words for `kind`. Telling me does nothing itself: it has those of a check.
    pub fn of(&self, kind: FixKind) -> &KindText {
        match kind {
            FixKind::Install => &self.kinds.install,
            FixKind::Reinstall => &self.kinds.reinstall,
            FixKind::PutBack => &self.kinds.put_back,
            FixKind::StartAgain => &self.kinds.start_again,
            FixKind::DownloadAgain => &self.kinds.download_again,
            FixKind::OtherAgent => &self.kinds.other_agent,
            FixKind::TellMe => &self.checking,
        }
    }
}

/// Why nothing is done until I say so, one for each [`HoldReason`](crate::messages::HoldReason).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeldTexts {
    /// `{stopped}`, from a [`KindText`].
    pub stopped: HeldText,
    /// A download of the model that I stopped.
    pub download: HeldDownload,
    pub closed_prompt: HeldText,
    /// `{command}`: what I can run myself.
    pub no_administrator: HeldText,
    pub network: HeldText,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeldText {
    /// Of a part EVY needs.
    pub text: String,
    /// Of a tool only some tasks need.
    pub tool: String,
    /// The label of the button that ends it.
    pub button: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeldDownload {
    pub text: String,
    /// How much of it is there, as `{got}`.
    pub text_at: String,
    /// The label of the button that goes on with it.
    pub button: String,
}

/// What stands in the details, one line for each fix of the list.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixRecordTexts {
    /// The `{kind}` as the list names it, and `{how}` it went: one of the others.
    pub line: String,
    /// For `{reason}`.
    pub failed: String,
    pub not_available: String,
    pub skipped: String,
    /// The reasons only the runner of the fixes has.
    pub silent: String,
    pub interrupted: String,
    pub needs: String,
    pub fits: String,
    /// It is there, so installing it would change nothing.
    pub installed: String,
    /// It is not there, which this fix needs.
    pub not_installed: String,
    /// This EVY did not install the program.
    pub not_evys: String,
    /// There is no pending update to go back from.
    pub no_update: String,
    pub repeated: String,
}

/// The question about the runs of a schedule that were missed. Each of the first three has when one was
/// due (`{when}`) and what it asks EVY (`{prompt}`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissedRunTexts {
    /// How `{when}` is written, for `strftime`.
    pub when: String,
    pub one: String,
    /// `{count}` of them, and when the latest was due.
    pub several: String,
    /// More than are counted, and when the first was due.
    pub many: String,
    /// Goes on from the first three: my other computers all said that they ran none.
    pub none_ran: ByCount,
    /// Goes on from the first three: `{computers}` are not connected, so the button `{run}` can run it a
    /// second time.
    pub unreached: ByCount,
    /// The label of the button that runs it once.
    pub run: String,
    pub skip: String,
}

/// The same said of one missed run and of more.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ByCount {
    pub one: String,
    pub several: String,
}

impl ByCount {
    pub fn of(&self, count: usize) -> &str {
        if count == 1 { &self.one } else { &self.several }
    }
}

/// Why EVY ended a task: a check of one of its steps could not be made.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unchecked {
    pub score_in_time: String,
    pub inputs: String,
    pub page: String,
    pub page_in_time: String,
    /// With the message given back, as are the next three.
    pub request: String,
    /// The model itself did not answer.
    pub request_unanswered: String,
    /// Nor did Claude, whom I chose for it.
    pub request_unanswered_by_claude: String,
}

/// What EVY says of a task that pauses, and asks before it goes on.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PausedTexts {
    /// `{why}`: what does not work.
    pub paused: String,
    pub carries_on: String,
    /// It starts again from my message.
    pub again: String,
    /// Whether to do `{step}` again, which may have happened.
    pub unsure: String,
    /// The labels of the two answers.
    pub repeat: String,
    pub skip: String,
    /// In the report of a scheduled run, which asks me nothing: `{step}` was not repeated.
    pub skipped: String,
}

/// What the agent is told when it goes on in its own chat: how it begins, and each list of steps there is
/// something in, one `step` to a line.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResumePrompt {
    pub begin: String,
    pub done: String,
    pub not_started: String,
    pub repeat: String,
    pub skip: String,
    pub step: String,
}

/// What stands under a message of mine that waits.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitingTexts {
    /// For the task in hand, or the messages before it.
    pub queued: String,
    pub getting_ready: String,
    /// `{tool}`
    pub updating: String,
    /// `{agent}`
    pub switching: String,
    /// `{agent}`
    pub switching_back: String,
    pub closing: String,
    /// `{name}`: the first part that does not work.
    pub failed: String,
    pub changing_model: String,
}

/// Why I cannot switch to the other agent now.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoSwitch {
    pub getting_ready: String,
    pub paused: String,
    /// `{tool}`
    pub updating: String,
    /// `{agent}`
    pub trying: String,
    /// `{agent}`
    pub switching: String,
    /// `{agent}`
    pub switching_back: String,
    pub closing: String,
    pub changing_model: String,
}

/// What EVY says of a change of the model.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelTexts {
    pub no_change: NoModelChange,
    /// What the address I type is called when it cannot be one.
    pub address: String,
    /// `{agent}` and `{reason}`
    pub not_written: String,
    /// `{agent}` and `{reason}`
    pub not_put_back: String,
}

/// Why I cannot change the model now.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoModelChange {
    pub getting_ready: String,
    pub running: String,
    /// `{tool}`
    pub updating: String,
    /// `{agent}`
    pub switching: String,
    /// `{agent}`
    pub trying: String,
    pub not_working: String,
    pub closing: String,
    pub changing: String,
    /// `{address}` and `{model}`: the variables that name them.
    pub set_by: String,
}

/// What EVY says while it runs on another agent than the one I chose, which is `{agent}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StandInTexts {
    /// `{reason}`, and `{other}`: the agent EVY runs on.
    pub notice: String,
    /// `{other}`
    pub status: String,
    /// The label of the button that has my agent checked again.
    pub try_again: String,
    /// `{version}`: my agent, with its version.
    pub back: String,
}

/// The agent EVY runs on while the one I chose does not work.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StandIn {
    pub agent: RuntimeKind,
    /// Why mine does not work, in a clause without its full stop.
    pub reason: String,
}

impl StandIn {
    /// What Settings and the agent switcher say of it, where I chose `mine`.
    pub fn status(&self, mine: RuntimeKind) -> String {
        let agents = [
            ("other", self.agent.display_name()),
            ("agent", mine.display_name()),
        ];
        fill(&REPAIR_TEXT.stand_in.status, &agents)
    }
}

/// Why EVY did not take a message, which I have back.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotTaken {
    /// `{limit}`, in bytes.
    pub too_long: String,
    /// `{limit}` messages wait.
    pub line_full: String,
    pub not_saved: String,
}

/// Around what EVY says in a conversation.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageTexts {
    /// The title of a conversation that has nothing else yet.
    pub conversation: String,
    /// The button that copies the raw error.
    pub copy_details: String,
}

/// Why a part does not work. Each goes on from the part's name.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reasons {
    /// Its check ran out of time.
    pub late: String,
    /// `{error}`: its check ended with none.
    pub broke: String,
    /// `{program}` was found there before.
    pub gone: String,
    /// `{program}` is not on this computer.
    pub no_claude: String,
    /// `{error}`: Claude Code's own words.
    pub claude_refused: String,
    /// `{address}`
    pub silent: String,
    /// `{error}`: the server's own words.
    pub refused: String,
    /// `{model}` and the `{address}` that does not have it.
    pub not_listed: String,
    /// `{why}` EVY could not make its own copy of the model.
    pub copy_not_made: String,
    /// `{why}` the model could not be read into memory.
    pub not_loaded: String,
    /// The server does not say how much context it gave the model.
    pub no_context: String,
    /// `{got}` of the `{want}` tokens EVY asks for.
    pub context_too_small: String,
    /// `{why}` it failed at a plain question.
    pub wrong_answer: String,
    /// `{why}` it failed at reading a request.
    pub wrong_reading: String,
    /// It answered `{said}`.
    pub said: String,
    /// It answered nothing EVY can read.
    pub wrong_shape: String,
    /// It said nothing for `{limit}` seconds.
    pub no_answer: String,
    /// `{doing}` took `{took}`, longer than `{limit}`, both in seconds.
    pub too_slow: String,
    /// What it did too slowly.
    pub answering: String,
    pub reading: String,
    /// The `{model}` only the agent's profile names does not work, for `{reason}`.
    pub agents_model: String,
    /// An agent refused to open a session, with this `{error}`.
    pub session: String,
    /// `{ids}`: what a stop left running.
    pub left_running: String,
    /// A download failed.
    pub no_network: String,
    /// `{error}`: why a stop could not tell that all of the last launch ended.
    pub not_stopped: String,
}

/// Why nothing but another EVY brings the classifier back, each a sentence without its full stop.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassifierTexts {
    /// The packaged models do not verify, or do not score as they were exported.
    pub damaged: String,
    pub no_program: String,
    /// The program is of another build than EVY.
    pub other_build: String,
}

/// The status line while the parts are checked.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusLine {
    /// `{passed}` of `{total}` required parts are ready.
    pub counting: String,
    /// The engine has not said yet which parts are required.
    pub starting: String,
}

/// The list behind the status line.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartList {
    /// A part's `{name}` and its `{state}`: one of the others, or the step that runs for it.
    pub line: String,
    pub ready: String,
    pub checking: String,
    /// For the part called `{name}`.
    pub waiting: String,
    /// For `{reason}`.
    pub failed: String,
}

/// How a part is, in a sentence that begins with its `{name}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct States {
    /// For `{reason}`.
    pub not_working: String,
    pub not_ready: String,
}

/// As the makers of models and of disks count it.
const GIGABYTE: u64 = 1_000_000_000;

/// What is done for a part now, where nothing else says it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Steps {
    pub downloading: String,
    /// `{percent}` of it is there.
    pub downloading_part: String,
    /// The same, with its `{size}`: [`Self::gigabytes`].
    pub downloading_sized: String,
    /// `{got}` of `{all}`, each with one digit after its point.
    pub gigabytes: String,
}

impl Steps {
    /// How far a download is, when it says so.
    pub fn download(&self, completed: Option<u64>, total: Option<u64>) -> String {
        match completed.zip(total) {
            Some((completed, total)) if total > 0 => {
                let percent = (completed.min(total) * 100 / total).to_string();
                match self.gigabytes(Some(completed), Some(total)) {
                    Some(size) => {
                        let values = [("percent", &*percent), ("size", &*size)];
                        fill(&self.downloading_sized, &values)
                    }
                    None => fill(&self.downloading_part, &[("percent", &percent)]),
                }
            }
            _ => self.downloading.clone(),
        }
    }

    /// How much of a download is there. `None`: it does not say, or it is too small to tell.
    pub fn gigabytes(&self, completed: Option<u64>, total: Option<u64>) -> Option<String> {
        let tenths = |bytes: u64| bytes / (GIGABYTE / 10);
        let shown = |bytes| format!("{}.{}", tenths(bytes) / 10, tenths(bytes) % 10);
        let (completed, total) = completed.zip(total)?;
        let values = [
            ("got", &*shown(completed.min(total))),
            ("all", &*shown(total)),
        ];
        (tenths(total) > 0).then(|| fill(&self.gigabytes, &values))
    }
}

crate::wire_enum! {
    /// A part of `config/parts.json`.
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
    pub enum PartId {
        DataFolder => "data_folder",
        ChatStore => "chat_store",
        PermissionStore => "permission_store",
        Settings => "settings",
        Sync => "sync",
        Ollama => "ollama",
        LocalModel => "local_model",
        Claude => "claude",
        Classifier => "classifier",
        Pi => "agent.pi",
        Hermes => "agent.hermes",
    }
}

impl PartId {
    /// The part that is the agent `kind`.
    pub fn agent(kind: RuntimeKind) -> PartId {
        match kind {
            RuntimeKind::Pi => PartId::Pi,
            RuntimeKind::Hermes => PartId::Hermes,
        }
    }

    /// The agent the part is; `None` for any other part.
    pub fn as_agent(self) -> Option<RuntimeKind> {
        RuntimeKind::ALL
            .into_iter()
            .find(|kind| PartId::agent(*kind) == self)
    }
}

crate::wire_enum! {
    /// A kind of fix of a part. The list has only the names.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum FixKind {
        /// It is not there.
        Install => "install",
        /// It is there and does not work, and EVY installed it.
        Reinstall => "reinstall",
        /// The copy an update set aside.
        PutBack => "put_back",
        StartAgain => "start_again",
        DownloadAgain => "download_again",
        OtherAgent => "other_agent",
        TellMe => "tell_me",
    }
}

/// How a part is doing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum PartHealth {
    /// Its check runs, or waits for what the part needs. So does its install.
    Checking,
    /// Its full check passed for what is there now.
    Ready,
    Failed {
        /// Without the part's name.
        reason: String,
    },
}

/// Something a part can do without: it is shown with the part and never fails it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SubCheck {
    pub name: String,
    /// Why it does not work. `None`: it does.
    pub failure: Option<String>,
}

/// A part that is required now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PartStatus {
    pub id: PartId,
    /// What it is called in a sentence, e.g. "the model EVY thinks with".
    pub name: String,
    pub health: PartHealth,
    /// What is done for it now, e.g. a step of its install.
    pub step: Option<String>,
    /// The part whose check has to pass first.
    pub waits_for: Option<PartId>,
    pub sub_checks: Vec<SubCheck>,
    /// What the last full check that counts was asked for, e.g. a version.
    pub checked: Option<String>,
}

/// `text` with a capital first letter, as a sentence or a line begins.
fn capitalized(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().into_iter().flat_map(char::to_uppercase);
    first.chain(letters).collect()
}

impl PartStatus {
    /// Its name as a sentence or a line begins with it.
    pub fn title(&self) -> String {
        capitalized(&self.name)
    }

    /// Its line in the list of `parts`, which has the part it waits for.
    pub fn line(&self, parts: &[PartStatus]) -> String {
        let list = &REPAIR_TEXT.list;
        let needed = |id| parts.iter().find(|part| part.id == id);
        let state = match (&self.health, &self.step, self.waits_for.and_then(needed)) {
            (PartHealth::Ready, ..) => list.ready.clone(),
            (PartHealth::Failed { reason }, ..) => fill(&list.failed, &[("reason", reason)]),
            (PartHealth::Checking, Some(step), _) => capitalized(step),
            (PartHealth::Checking, None, Some(other)) => {
                fill(&list.waiting, &[("name", &other.name)])
            }
            (PartHealth::Checking, None, None) => list.checking.clone(),
        };
        fill(&list.line, &[("name", &self.title()), ("state", &state)])
    }

    /// Why it holds the work back, in a sentence without its full stop. `None` when it is ready.
    pub fn trouble(&self) -> Option<String> {
        let states = &REPAIR_TEXT.states;
        let name = self.title();
        match &self.health {
            PartHealth::Ready => None,
            PartHealth::Checking => Some(fill(&states.not_ready, &[("name", &name)])),
            PartHealth::Failed { reason } => {
                // A reason that ends with a sentence of its own brings that sentence's stop.
                let values = [("name", &*name), ("reason", reason.trim_end_matches('.'))];
                Some(fill(&states.not_working, &values))
            }
        }
    }
}

/// What is wrong with each of `parts`.
pub fn troubles(parts: &[PartStatus]) -> String {
    let each: Vec<String> = parts.iter().filter_map(PartStatus::trouble).collect();
    each.join(". ")
}

/// How far the checks of `parts` are, for the status line.
pub fn progress(parts: &[PartStatus]) -> String {
    let texts = &REPAIR_TEXT.status_line;
    if parts.is_empty() {
        return texts.starting.clone();
    }
    let ready = |part: &&PartStatus| part.health == PartHealth::Ready;
    let passed = parts.iter().filter(ready).count().to_string();
    let total = parts.len().to_string();
    fill(&texts.counting, &[("passed", &passed), ("total", &total)])
}

/// Why nothing goes out to an agent. When several hold, it is the first in this order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "why", rename_all = "snake_case")]
pub enum Blocked {
    Closing,
    /// A switch failed, and EVY goes back to `to`.
    SwitchingBack {
        to: RuntimeKind,
    },
    Switching {
        to: RuntimeKind,
    },
    Updating {
        /// The name messages use.
        tool: String,
    },
    /// The model I chose is checked, to be used from then on.
    ChangingModel,
    /// Required parts that failed.
    Failed {
        parts: Vec<PartStatus>,
    },
    /// Required parts that are being checked.
    GettingReady {
        parts: Vec<PartStatus>,
    },
}

impl Blocked {
    /// What a message of mine that it holds back waits for.
    pub fn waiting(&self) -> String {
        let texts = &REPAIR_TEXT.waiting;
        let agent = |text, to: RuntimeKind| fill(text, &[("agent", to.display_name())]);
        match self {
            Blocked::Closing => texts.closing.clone(),
            Blocked::SwitchingBack { to } => agent(&texts.switching_back, *to),
            Blocked::Switching { to } => agent(&texts.switching, *to),
            Blocked::Updating { tool } => fill(&texts.updating, &[("tool", tool)]),
            Blocked::ChangingModel => texts.changing_model.clone(),
            Blocked::Failed { parts } => {
                let name = parts.first().map_or("EVY", |part| part.name.as_str());
                fill(&texts.failed, &[("name", name)])
            }
            Blocked::GettingReady { .. } => texts.getting_ready.clone(),
        }
    }
}
