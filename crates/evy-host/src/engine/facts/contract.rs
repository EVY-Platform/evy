//! `config/contracts/tool-facts.json`: what each runtime's native tools do, and how its file tools
//! read a path.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use anyhow::{Result, ensure};
use evy_contracts::accounts::{ACCOUNTS, AccountAction};
use evy_contracts::runtime_names::{RuntimeKind, mcp_tool_name};
use evy_contracts::{MCP, load};
use serde::Deserialize;

use crate::engine::policy::table::{EffectKind, PERMISSIONS};

const TOOL_FACTS_JSON: &str = include_str!("../../../../../config/contracts/tool-facts.json");

pub(crate) static TOOL_FACTS: LazyLock<ToolFacts> = LazyLock::new(|| {
    load(
        ("config/contracts/tool-facts.json", TOOL_FACTS_JSON),
        ToolFacts::validate,
    )
});

/// `config/contracts/tool-facts.json`.
/// The names the runtimes call the other account tools by. Each call is checked.
pub(crate) static ACCOUNT_TOOLS: LazyLock<BTreeMap<String, AccountAction>> = LazyLock::new(|| {
    (ACCOUNTS.here().filter(|tool| !tool.action.is_own()))
        .map(|tool| (mcp_tool_name(&MCP.server_name, &tool.name), tool.action))
        .collect()
});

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
    pub accounts: AccountRules,
    pub native_questions: NativeQuestions,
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
    /// A tool of `accounts.json` ([`AccountRules::tools`]).
    Account {
        action: AccountAction,
        /// What it touches, as a decision table resource.
        nature: String,
        /// What it does when nobody else gets anything of it.
        effect: EffectKind,
    },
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccountRules {
    /// What I call mine of a resource when only one account is connected.
    pub names: BTreeMap<String, Vec<String>>,
    /// One for each account tool that is checked.
    pub tools: Vec<ToolRule>,
}

impl AccountRules {
    pub(super) fn rule(&self, wanted: AccountAction) -> Option<&ToolRule> {
        (self.tools.iter())
            .find(|rule| matches!(rule, ToolRule::Account { action, .. } if *action == wanted))
    }
}

impl ToolFacts {
    pub(crate) fn rule(&self, runtime: RuntimeKind, tool: &str) -> Option<&ToolRule> {
        (self.tools.get(&runtime).and_then(|tools| tools.get(tool)))
            .or_else(|| self.browser.tools.get(tool))
            .or_else(|| self.accounts.rule(*ACCOUNT_TOOLS.get(tool)?))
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
        for nature in self.accounts.names.keys() {
            ensure!(resources.contains_key(nature), "unknown resource {nature}");
        }
        for tool in &ACCOUNTS.tools {
            let nature = match self.accounts.rule(tool.action) {
                Some(ToolRule::Account { nature, .. }) => resources.contains_key(nature),
                _ => false,
            };
            ensure!(
                nature != tool.action.is_own(),
                "the account tool {} needs a rule with a known resource, unless it is EVY's own",
                tool.name
            );
        }
        for runtime in RuntimeKind::ALL {
            ensure!(self.tools.contains_key(&runtime), "no tools for {runtime}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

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
        for part in ["files", "shell", "browser"] {
            let unknown = with(&|facts| facts[part]["nature"] = Value::from("nothing"));
            assert!(unknown.is_err(), "{part}");
        }
        let missing = with(&|facts| {
            let subjects = facts["browser"]["subjects"].as_object_mut().unwrap();
            let first = subjects.keys().next().unwrap().clone();
            subjects.remove(&first);
        });
        assert!(missing.is_err());
    }
}
