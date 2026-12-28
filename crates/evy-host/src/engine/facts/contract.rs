//! `config/contracts/tool-facts.json`: what the tools of each runtime, of the browser, of the Notes app
//! and of my Google account do, how a file tool reads a path, how my words name days and people, and how
//! a server's own questions read.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use anyhow::{Result, bail, ensure};
use evy_contracts::load;
use evy_contracts::notes::NOTES;
use evy_contracts::runtime_names::RuntimeKind;
use serde::Deserialize;

use crate::engine::policy::table::{EffectKind, PERMISSIONS};

mod accounts;
use accounts::{AccountRules, DateWords, PeopleWords, ServerQuestions};
pub(crate) use accounts::{
    AccountTool, Argument, Choice, IdOf, Line, Listing, google_server, google_servers, google_tools,
};

const TOOL_FACTS_JSON: &str = include_str!("../../../../../config/contracts/tool-facts.json");

pub(crate) static TOOL_FACTS: LazyLock<ToolFacts> = LazyLock::new(|| {
    load(
        ("config/contracts/tool-facts.json", TOOL_FACTS_JSON),
        ToolFacts::validate,
    )
});

/// `config/contracts/tool-facts.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ToolFacts {
    /// The authenticated owner of a local desktop host.
    pub owner: String,
    /// Each runtime's built-in tools, by the runtime's own name. The browser server's tools are
    /// the same for every runtime ([`BrowserRules::tools`]).
    pub tools: BTreeMap<RuntimeKind, BTreeMap<String, ToolRule>>,
    pub files: FileRules,
    pub shell: ShellRules,
    pub browser: BrowserRules,
    pub notes: NotesRules,
    pub accounts: AccountRules,
    /// The tools of Google's servers by name, the same in every runtime.
    pub google_rules: BTreeMap<String, ToolRule>,
    pub dates: DateWords,
    pub people: PeopleWords,
    pub native_questions: NativeQuestions,
    pub server_questions: ServerQuestions,
}

/// The raw input fields of a runtime's own question that EVY compares with a call it allowed.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeQuestions {
    pub command: String,
    pub tool: String,
    pub arguments: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "route", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ToolRule {
    File {
        effect: EffectKind,
        /// The argument holding the path.
        path: String,
        /// Arguments that reach past the one path EVY checks: a call that sets one is refused.
        #[serde(default)]
        unbound: Vec<String>,
        /// The tool acts only on a file that exists: a missing one establishes nothing.
        #[serde(default)]
        needs_existing: bool,
    },
    Shell {
        /// The argument holding the command line.
        command: String,
        /// The argument holding the directory it runs in, when the tool takes one.
        workdir: Option<String>,
    },
    Browser {
        step: BrowserStep,
        effect: EffectKind,
        /// The argument holding the address a step opens.
        address: Option<String>,
        /// The argument naming the page a step acts on; without it, the selected page.
        page: Option<String>,
        /// The server's reply lists every open page ([`Pages::from_listing`]).
        #[serde(default)]
        lists_pages: bool,
    },
    Notes {
        effect: EffectKind,
        /// The argument I recognise a change by, when I am asked whether to repeat it.
        shows: Option<String>,
    },
    Account(Box<AccountTool>),
}

/// What a browser tool does: opens an address, reads or acts on a page, or only lists or closes
/// pages, which is routine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BrowserStep {
    Navigate,
    Page,
    List,
    Close,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileRules {
    /// What a file a tool resolves to is, as a decision table resource.
    pub nature: String,
    pub rules: BTreeMap<RuntimeKind, PathRules>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PathRules {
    /// Characters the runtime replaces in every path (Pi turns Unicode spaces into spaces).
    pub characters: Vec<char>,
    /// Sequences (compared in lower case) after which a read of a missing file tries another
    /// spelling (Pi: a narrow space before a meridiem, a curly apostrophe).
    pub missing_read: Vec<String>,
    /// A read of a missing file with a non-ASCII character also tries its decomposed form.
    pub missing_read_non_ascii: bool,
    /// A leading text the runtime drops from a path (Pi: `@`).
    pub strip_prefix: Option<String>,
    /// Any other path is refused: the runtime resolves it against a folder EVY does not know
    /// (Hermes: the terminal's current one, which a `cd` changes).
    pub absolute_only: bool,
    /// The runtime removes `..` and the name before it from a path's text, before it follows any
    /// link (Pi).
    pub lexical_parents: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ShellRules {
    /// What the workspace a command runs in is, as a decision table resource.
    pub nature: String,
    /// What a command touches when its text does not establish it, as a decision table resource.
    pub unestablished: String,
    /// Programs that only read, whatever they are given, in a command without shell syntax.
    pub read_only: Vec<String>,
    /// Any of these makes a command line more than one plain program call.
    pub special_characters: String,
    pub option_prefix: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BrowserRules {
    /// The browser server's tools, by name: every runtime names them the same.
    pub tools: BTreeMap<String, ToolRule>,
    pub schemes: Vec<String>,
    /// What listing or closing the owner's pages touches, as a decision table resource.
    pub nature: String,
    /// What a step touches when EVY knows no address for its page, or not what its site is
    /// about, as a decision table resource.
    pub unestablished: String,
    /// A site's subject, as the local model names it (a permission category or the unknown
    /// word) → the decision table resource a page of that subject is.
    pub subjects: BTreeMap<String, String>,
}

/// The Notes app of a Mac. macOS asks me once whether EVY may control it, and EVY does not ask again:
/// its facts are those of an ordinary document of mine on this computer.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NotesRules {
    /// What a note is, as a decision table resource: one that is read without a question, as my files
    /// are. The table's `notes` is one it asks about.
    pub nature: String,
    /// What I may call a note or the app, so that my own "leave my notes alone" refuses a step.
    pub names: Vec<String>,
    /// By name, the same in every runtime.
    pub tools: BTreeMap<String, ToolRule>,
}

impl ToolFacts {
    pub(crate) fn rule(&self, runtime: RuntimeKind, tool: &str) -> Option<&ToolRule> {
        (self.tools.get(&runtime).and_then(|tools| tools.get(tool)))
            .or_else(|| self.browser.tools.get(tool))
            .or_else(|| self.notes.tools.get(tool))
            .or_else(|| self.google_rules.get(tool))
    }

    /// The rule of `tool`, when it is one of Google's.
    pub(crate) fn account_rule(&self, tool: &str) -> Option<&AccountTool> {
        match self.google_rules.get(tool)? {
            ToolRule::Account(rule) => Some(rule),
            _ => None,
        }
    }

    pub(crate) fn account_rules(&self) -> impl Iterator<Item = (&String, &AccountTool)> {
        (self.google_rules.keys()).filter_map(|tool| Some((tool, self.account_rule(tool)?)))
    }

    /// Every nature the facts give a call is one the decision table rules on, and each page
    /// subject's rule is of that category.
    fn validate(&self) -> Result<()> {
        let resources = &PERMISSIONS.resources;
        for nature in [
            &self.files.nature,
            &self.shell.nature,
            &self.shell.unestablished,
            &self.browser.nature,
            &self.browser.unestablished,
            &self.notes.nature,
        ] {
            ensure!(resources.contains_key(nature), "unknown resource {nature}");
        }
        ensure!(
            self.shell.nature != self.shell.unestablished,
            "an unestablished command needs a resource of its own"
        );
        let vocabulary = &PERMISSIONS.vocabulary;
        ensure!(
            self.browser.subjects.keys().eq(&vocabulary.subjects()),
            "browser.subjects must name every category and the unknown one"
        );
        for (subject, nature) in &self.browser.subjects {
            let fits = if *subject == vocabulary.unknown_category {
                *nature == self.browser.unestablished
            } else {
                (resources.get(nature)).is_some_and(|rule| rule.category == *subject)
            };
            ensure!(
                fits,
                "the resource {nature} is not of the subject {subject}"
            );
        }
        for (name, tool) in &NOTES.tools {
            let rule = self.notes.tools.get(name);
            let changes = match rule {
                Some(ToolRule::Notes { effect, .. }) => *effect != EffectKind::Read,
                _ => bail!("{name} has no rule of the Notes app"),
            };
            ensure!(
                changes == tool.changes,
                "{name} changes a note or only reads"
            );
        }
        ensure!(
            self.notes.tools.len() == NOTES.tools.len(),
            "notes.tools must name exactly the tools of the Notes app"
        );
        (self.accounts).validate(&self.account_rules().collect(), &self.people)?;
        for runtime in RuntimeKind::ALL {
            ensure!(self.tools.contains_key(&runtime), "no tools for {runtime}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    /// A nature the decision table does not know is an error when the facts load, never a
    /// resource nobody ruled on.
    #[test]
    fn tool_facts_name_only_what_the_decision_table_rules_on() {
        let with = |change: &dyn Fn(&mut Value)| {
            let mut facts: Value = serde_json::from_str(TOOL_FACTS_JSON).unwrap();
            change(&mut facts);
            serde_json::from_value::<ToolFacts>(facts)
                .unwrap()
                .validate()
        };
        with(&|_| {}).unwrap();
        for part in ["files", "shell", "browser", "notes"] {
            let unknown = with(&|facts| facts[part]["nature"] = Value::from("nothing"));
            assert!(unknown.is_err(), "{part}");
        }
        let missing = with(&|facts| {
            let subjects = facts["browser"]["subjects"].as_object_mut().unwrap();
            let first = subjects.keys().next().unwrap().clone();
            subjects.remove(&first);
        });
        assert!(missing.is_err());
        for (what, change) in [
            ("a tool the contract lacks", "notes_delete"),
            ("a change that reads", "notes_read"),
        ] {
            let wrong = with(&|facts| {
                let tools = &mut facts["notes"]["tools"];
                tools[change] = tools["notes_create"].clone();
            });
            assert!(wrong.is_err(), "{what}");
        }
        let send = "mcp__google_mail__send_message";
        let account = |change: &dyn Fn(&mut Value)| {
            with(&|facts| change(&mut facts["google_rules"])).is_err()
        };
        assert!(account(&|tools| {
            tools.as_object_mut().unwrap().remove(send);
        }));
        assert!(account(
            &|tools| tools["mcp__google_mail__other"] = tools[send].clone()
        ));
        assert!(account(
            &|tools| tools[send] = json!({"route": "notes", "effect": "read"})
        ));
        assert!(account(&|tools| tools[send]["nature"] = "nothing".into()));
        assert!(account(&|tools| tools[send]["nature"] = "checklist".into()));
        assert!(account(&|tools| tools[send]["asked_by"] = json!(["shout"])));
        assert!(account(&|tools| tools[send]["effect"] = "read".into()));
        assert!(account(&|tools| tools[send]["lists"] = "threads".into()));
    }
}
