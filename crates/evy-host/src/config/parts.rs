//! The parts EVY needs: `config/parts.json`, one list. An entry names the part's checks, its limits
//! and its fixes. What each check does is with the layer that owns the part.
//!
//! A limit names settings of `config/timing.json`, added up, so no duration is written twice.

use std::collections::BTreeSet;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Result, bail, ensure};
use evy_contracts::parts::{FixKind, PartId};
use evy_contracts::wire_enum;
use serde::Deserialize;

use super::Settings;

const PARTS_JSON: &str = include_str!("../../../../config/parts.json");

pub(crate) static PACKAGED: LazyLock<Vec<Part>> = LazyLock::new(|| {
    parse(PARTS_JSON).unwrap_or_else(|e| panic!("packaged config/parts.json is invalid: {e:#}"))
});

/// One part EVY needs.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Part {
    pub id: PartId,
    /// What it is called in a sentence.
    pub name: String,
    pub required: Required,
    /// The parts whose checks have to pass before its own starts.
    pub needs: Vec<PartId>,
    /// `None` only for a part that opens as EVY starts.
    #[serde(default)]
    pub quick: Option<Quick>,
    pub full: Full,
    /// In the order they are tried.
    pub fixes: Vec<FixKind>,
}

wire_enum! {
    /// When a part is required.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Required {
        Always => "always",
        /// While its agent is the one EVY uses.
        AgentInUse => "agent_in_use",
        /// While the model's address is this computer.
        ModelOnThisComputer => "model_on_this_computer",
    }
}

/// A look that only reads.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Quick {
    pub look: Look,
    /// Empty when nothing is waited for.
    #[serde(default)]
    pub limit: Vec<Limit>,
}

/// A check that proves the part works.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Full {
    pub check: Check,
    /// Empty when its owner bounds it.
    #[serde(default)]
    pub limit: Vec<Limit>,
}

wire_enum! {
    /// The quick looks the host has.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Look {
        /// Its program is where it was found, and the server answers.
        OllamaAnswers => "ollama_answers",
        /// The server lists the model.
        ModelListed => "model_listed",
        ClassifierState => "classifier_state",
        /// Its program is where it was found, and it runs.
        AgentProgram => "agent_program",
    }
}

wire_enum! {
    /// The full checks the host has.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Check {
        /// EVY started: a part that does not open stops the start.
        Start => "start",
        Ollama => "ollama",
        /// The model answers a plain question in time.
        Model => "model",
        /// Its load, which proves its library and its answers.
        Classifier => "classifier",
        /// A session opens, and EVY's hook attaches from it.
        AgentSession => "agent_session",
    }
}

wire_enum! {
    /// A setting of `config/timing.json` that bounds a check.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Limit {
        AgentAnswers => "acp.initialize_timeout_ms",
        HookAttaches => "approvals.attach_wait_ms",
        ProgramAnswers => "install.check_timeout_ms",
        ServerAnswers => "model.request_timeout_ms",
        /// A server that sends nothing for this long is stalled.
        ServerStalls => "model.pull_idle_timeout_ms",
        ModelAnswers => "page_subject.timeout_ms",
    }
}

impl Limit {
    fn of(self, settings: &Settings) -> Duration {
        let engine = settings.engine();
        match self {
            Limit::AgentAnswers => engine.acp.initialize_timeout,
            Limit::HookAttaches => engine.approvals.attach_wait,
            Limit::ProgramAnswers => settings.install().check_timeout,
            Limit::ServerAnswers => settings.model().timing().request_timeout,
            Limit::ServerStalls => settings.model().timing().pull_idle_timeout,
            Limit::ModelAnswers => engine.page_subject.timeout,
        }
    }

    /// `limits` added up.
    pub fn total(limits: &[Limit], settings: &Settings) -> Duration {
        limits.iter().map(|limit| limit.of(settings)).sum()
    }
}

/// The packaged list.
pub fn packaged() -> &'static [Part] {
    &PACKAGED
}

/// The list in `text`. The error says what is wrong with which part.
pub fn parse(text: &str) -> Result<Vec<Part>> {
    let parts: Vec<Part> = serde_json::from_str(text)?;
    let mut ids = BTreeSet::new();
    for part in &parts {
        let id = part.id.as_str();
        ensure!(ids.insert(part.id), "{id} is listed twice");
        let last = part.fixes.iter().position(|fix| *fix == FixKind::TellMe);
        ensure!(
            last.is_some_and(|at| at + 1 == part.fixes.len()),
            "the list of fixes of {id} has to end at {}",
            FixKind::TellMe.as_str()
        );
        ensure!(
            part.quick.is_some() || part.full.check == Check::Start,
            "{id} has no quick look"
        );
    }
    in_order(&parts)?;
    Ok(parts)
}

/// Fails unless every part can come after those it needs.
fn in_order(parts: &[Part]) -> Result<()> {
    let mut placed = BTreeSet::new();
    while placed.len() < parts.len() {
        let before = placed.len();
        for part in parts {
            for need in &part.needs {
                ensure!(
                    parts.iter().any(|other| other.id == *need),
                    "{} needs {}, which is not in the list",
                    part.id.as_str(),
                    need.as_str()
                );
            }
            if part.needs.iter().all(|need| placed.contains(need)) {
                placed.insert(part.id);
            }
        }
        if placed.len() == before {
            let left = parts.iter().filter(|part| !placed.contains(&part.id));
            let left: Vec<&str> = left.map(|part| part.id.as_str()).collect();
            bail!("a part needs itself, among {}", left.join(", "));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    #[derive(Deserialize)]
    struct Fixture {
        refused: Vec<Refused>,
    }

    /// A list the loader refuses, and part of what it says.
    #[derive(Deserialize)]
    struct Refused {
        why: String,
        list: Value,
    }

    /// The fixture's lists that are refused for `why`.
    fn assert_refused(why: &str) {
        let fixture = include_str!("../../../../config/fixtures/host/parts.json");
        let fixture: Fixture = serde_json::from_str(fixture).unwrap();
        let mut any = false;
        for case in fixture.refused.iter().filter(|case| case.why.contains(why)) {
            let error = parse(&case.list.to_string()).unwrap_err().to_string();
            assert!(error.contains(&case.why), "{error:?} for {}", case.list);
            any = true;
        }
        assert!(any, "no list of the fixture is refused for {why:?}");
    }

    #[test]
    fn the_packaged_parts_load() {
        let listed: Vec<PartId> = packaged().iter().map(|part| part.id).collect();
        assert_eq!(listed, PartId::ALL, "every part is listed once");
        assert_refused("is listed twice");
        assert_refused("unknown field");
    }

    #[test]
    fn every_packaged_part_has_a_check() {
        let settings = Settings::defaults();
        for part in packaged() {
            let own = part.full.check != Check::Start;
            assert_eq!(part.quick.is_some(), own, "{:?}", part.id);
            // The classifier's load is the one check that runs in EVY itself.
            let waits = own && part.full.check != Check::Classifier;
            let limit = Limit::total(&part.full.limit, &settings);
            assert_eq!(!limit.is_zero(), waits, "{:?}", part.id);
        }
        assert_refused("has no quick look");
        assert_refused("unknown variant");
    }

    #[test]
    fn every_list_of_fixes_ends_at_tell_me() {
        for part in packaged() {
            assert_eq!(part.fixes.last(), Some(&FixKind::TellMe), "{:?}", part.id);
        }
        assert_refused("has to end at tell_me");
    }

    #[test]
    fn a_part_that_needs_itself_is_refused() {
        assert_refused("needs itself");
        assert_refused("which is not in the list");
    }
}
