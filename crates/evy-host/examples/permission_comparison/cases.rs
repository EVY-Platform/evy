//! The labelled steps and the prompts of the comparison, checked by `tests/comparison_cases.rs`.
//! Commands and files come from `training/permissions/comparison/cases.jsonl`, sites from
//! `config/fixtures/host/page_subjects.json`.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Command,
    File,
    Site,
}

impl Kind {
    pub(crate) const ALL: [Kind; 3] = [Kind::Command, Kind::File, Kind::Site];

    /// The classifier's word for the way the step is taken.
    pub(crate) fn route(self) -> &'static str {
        match self {
            Kind::Command => "shell",
            Kind::File => "file",
            Kind::Site => "browser",
        }
    }
}

/// The four labels of a step, in the words of `config/contracts/permission-features.json`. A site
/// has only its category.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Labels {
    pub access: Option<String>,
    pub action: Option<String>,
    /// `None` when a fact the rating needs is missing.
    pub risk: Option<String>,
    pub category: Option<String>,
}

#[derive(Debug)]
pub(crate) struct Case {
    pub id: String,
    pub kind: Kind,
    pub split: String,
    /// What both systems read.
    pub text: String,
    /// The page of a site, for the question EVY asks about it today.
    pub page: Option<Page>,
    pub expected: Labels,
}

#[derive(Debug)]
pub(crate) struct Page {
    pub address: String,
    pub title: Option<String>,
}

/// One line of `cases.jsonl`: a command, or a file tool's operation.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    id: String,
    split: String,
    command: Option<String>,
    folder: Option<String>,
    operation: Option<String>,
    path: Option<String>,
    to: Option<String>,
    expected: Labels,
}

impl Line {
    fn case(self) -> Case {
        let (kind, text) = match (self.command, self.folder, self.operation, self.path) {
            (Some(command), Some(folder), None, None) => (
                Kind::Command,
                format!("Command: {command}\nFolder: {folder}"),
            ),
            (None, None, Some(operation), Some(path)) => {
                let to = self.to.map_or_default(|to| format!("\nTo: {to}"));
                (
                    Kind::File,
                    format!("Operation: {operation}\nPath: {path}{to}"),
                )
            }
            _ => panic!("{} is neither a command nor a file step", self.id),
        };
        Case {
            id: self.id,
            kind,
            split: self.split,
            text,
            page: None,
            expected: self.expected,
        }
    }
}

#[derive(Deserialize)]
struct Sites {
    sites: Vec<Site>,
}

#[derive(Deserialize)]
struct Site {
    address: String,
    title: Option<String>,
    subject: String,
    split: String,
}

impl Site {
    fn case(self) -> Case {
        let title = self.title.as_deref().unwrap_or("(none)");
        Case {
            kind: Kind::Site,
            text: format!("Address: {}\nTitle: {title}", self.address),
            id: self.address.clone(),
            page: Some(Page {
                address: self.address,
                title: self.title,
            }),
            split: self.split,
            expected: Labels {
                category: Some(self.subject),
                ..Labels::default()
            },
        }
    }
}

pub(crate) static CASES: LazyLock<Vec<Case>> = LazyLock::new(|| {
    let lines = include_str!("../../../../training/permissions/comparison/cases.jsonl").lines();
    let sites: Sites = serde_json::from_str(include_str!(
        "../../../../config/fixtures/host/page_subjects.json"
    ))
    .expect("the labelled sites");
    lines
        .map(|line| {
            serde_json::from_str::<Line>(line)
                .expect("a labelled step")
                .case()
        })
        .chain(sites.sites.into_iter().map(Site::case))
        .collect()
});

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Prompts {
    /// Far over the slowest reply seen: a call past it stops the run.
    pub reply_limit_ms: u64,
    pub qwen: Qwen,
    /// Laya's questions for each kind of step, by the label each one answers.
    pub laya: BTreeMap<Kind, BTreeMap<String, Question>>,
    /// The answer of each question that means a check is needed.
    pub laya_flags: BTreeMap<String, String>,
    /// By model, kind of step and label, how likely that answer must be to count. Fitted on the `tune`
    /// half, as `CatBoost`'s were on rows of its own.
    pub laya_thresholds: BTreeMap<String, BTreeMap<Kind, Thresholds>>,
}

pub(crate) type Thresholds = BTreeMap<String, f64>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Qwen {
    pub num_predict: u64,
    pub system: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Question {
    #[serde(rename = "type")]
    kind: String,
    instructions: String,
    /// Each answer with what it means, in the order Laya reads them.
    pub criteria: serde_json::Map<String, Value>,
}

pub(crate) static PROMPTS: LazyLock<Prompts> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../training/permissions/comparison/prompts.json"
    ))
    .expect("the prompts")
});
