//! From a native tool call to policy facts: what a runtime's hook sent (its own tool name and
//! the arguments as the model wrote them), with what the host observed on disk for a file tool
//! ([`observe`]), becomes the [`Facts`] the decision table assesses.
//!
//! The mapping is a resource, `config/contracts/tool-facts.json`, so both runtimes are described
//! the same way and an equivalent effect through another route builds the same facts:
//!
//! | Route | Facts |
//! | --- | --- |
//! | File (`read`, `write`, `edit`; `read_file`, `search_files`, `write_file`, `patch`) | The path the host resolved and judged after links ([`observe`]). Inside the workspace or outside it, it is an ordinary file of the owner's, named by its absolute path. A change records the target version the host read: the digest of an existing file, which makes a write an edit, or that the file is new. A path the host cannot establish establishes nothing, so the operation pauses. A change to EVY's own folder outside the workspace, a Hermes argument no checked path binds, a Hermes path that is not absolute, or a Pi path whose `..` could mean another file is refused. |
//! | Shell (`bash`, `terminal`) | The workspace, or nothing established (below). |
//! | Browser (the browser's own MCP server: `navigate_page`, `click`, `fill`, ...) | The page, or nothing established (below). |
//! | Any other tool | Nothing is established: the operation pauses. |
//!
//! **Shell.** The folder the command runs in and every other word of its text are each resolved as
//! a path, lexically (`.` and `..`). With all of them inside the runtime's workspace and no shell
//! syntax, the resource is the workspace. A command that names a path outside it, or uses shell
//! syntax that can hide what it touches, has a resource that is not established (the contract's
//! `unestablished` resource, nothing sensitive claimed): it still runs, because Phase 1 does not
//! isolate the shell. A program from the contract's read-only list with no shell syntax reads; any
//! other command runs.
//!
//! **Browser.** Each tool is a step: one that opens an address (the address is its argument), one
//! that reads or acts on a page (the page is its argument, else the selected page), or one that
//! only lists or closes pages, which is routine. A page is the address the latest tab list the
//! server printed gives it ([`Pages`]).
//!
//! - With an `http`/`https` address the resource is that page, private to the owner (the browser
//!   is theirs and signed in). What the page is comes from its site's subject: the local model
//!   names it once per site from the address and the title ([`Subjects`], filled by the engine),
//!   and the contract's `subjects` map each subject to a resource of the decision table.
//! - Until a site's subject is known, and when the model cannot name it, nothing is established and
//!   the step still runs. So it is with no known address: Phase 1 does not look inside the browser
//!   (redirects, pop-ups and what a script does are not seen).
//! - The site (host and port) is the operation's account, so a grant given on a page holds for that
//!   site only. The site and the page's title are its names, which the owner's request can name.
//!
//! Only [`observe`] reads the file system, and nothing names a category or a risk:
//! [`super::policy::assess`] does that from the facts.

mod observe;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::Value;

use super::intent::PageQuestion;
use super::policy::{Destination, Effect, Facts, Place, Resource, Route, Scope, Visibility};
use crate::contracts::{Denial, MCP, load};
use crate::engine::policy::table::{Audience, EffectKind, PERMISSIONS};
use crate::runtime_names::{RuntimeKind, mcp_tool_name};
use anyhow::{Result, ensure};
#[cfg(test)]
pub(crate) use observe::observe;
pub(crate) use observe::{Look, Observation, PathContext, Target, Version, pin_workspace, within};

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
        /// The server's reply lists every open page ([`BrowserRules::page_list`]).
        #[serde(default)]
        lists_pages: bool,
    },
}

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
    pub page_list: PageList,
}

/// How the server's replies list the open pages: after `heading`, one line per page,
/// `<id><separator><title><address_open><address><address_close>` (or `<id><separator><address>`
/// for a page without a title), then any of `selected` and `suffixes`. The list ends at the next
/// line starting with `section_prefix`. An address never holds a space.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageList {
    pub heading: String,
    pub section_prefix: String,
    pub separator: String,
    pub address_open: String,
    pub address_close: String,
    /// Marks the selected page.
    pub selected: String,
    /// Other labels after the address, each with a value without spaces.
    pub suffixes: Vec<String>,
}

impl ToolFacts {
    pub(super) fn rule(&self, runtime: RuntimeKind, tool: &str) -> Option<&ToolRule> {
        (self.tools.get(&runtime).and_then(|tools| tools.get(tool)))
            .or_else(|| self.browser.tools.get(tool))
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
        for runtime in RuntimeKind::ALL {
            ensure!(self.tools.contains_key(&runtime), "no tools for {runtime}");
        }
        Ok(())
    }
}

/// The names the runtimes call the tools of EVY's own MCP server by.
pub(crate) static OWN_TOOLS: LazyLock<BTreeSet<String>> = LazyLock::new(|| {
    (MCP.tools.iter())
        .map(|tool| mcp_tool_name(&MCP.server_name, &tool.name))
        .collect()
});

const TOOL_FACTS_JSON: &str = include_str!("../../../../config/contracts/tool-facts.json");

pub(crate) static TOOL_FACTS: LazyLock<ToolFacts> = LazyLock::new(|| {
    load(
        ("config/contracts/tool-facts.json", TOOL_FACTS_JSON),
        ToolFacts::validate,
    )
});

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Shown {
    File {
        path: String,
    },
    Command {
        command: String,
        folder: String,
    },
    /// A web page: its site (host and port) and its address.
    Page {
        site: String,
        url: String,
    },
    Unknown,
}

#[derive(Clone)]
pub(crate) struct Derived {
    pub facts: Facts,
    pub shown: Shown,
    /// A page on a site whose subject EVY does not know yet: what to ask the local model.
    pub query: Option<PageQuery>,
    /// The file a file tool acts on, as the host found it.
    pub target: Option<Target>,
    /// Why the call is refused before any rule.
    pub refusal: Option<Denial>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PageQuery {
    pub site: String,
    pub question: PageQuestion,
}

/// Each site's subject, as the local model named it, for the life of the host process.
pub(crate) type Subjects = HashMap<String, String>;

impl Derived {
    /// `facts`, shown as `shown`, with no question, file or refusal.
    fn of(facts: Facts, shown: Shown) -> Derived {
        Derived {
            facts,
            shown,
            query: None,
            target: None,
            refusal: None,
        }
    }
}

/// Payloads and paths stay out of logs.
impl fmt::Debug for Derived {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Derived")
            .field("route", &self.facts.route)
            .finish_non_exhaustive()
    }
}

/// `observed` is what [`observe`] found for this call.
pub(crate) fn derive(
    paths: &PathContext,
    rule: Option<&ToolRule>,
    arguments: &Value,
    observed: &Observation,
    pages: &Pages,
    subjects: &Subjects,
) -> Derived {
    let text = |name: &str| arguments.get(name).and_then(Value::as_str);
    match rule {
        Some(ToolRule::File {
            effect,
            needs_existing,
            ..
        }) => file(*effect, *needs_existing, observed),
        Some(ToolRule::Shell { workdir, .. }) => {
            let Some(command) = command(rule, arguments) else {
                return unresolved(Route::Shell, Shown::Unknown);
            };
            // A command's words are judged as text, against the workspace root as configured.
            let cwd = paths.cwd.to_string_lossy();
            let folder = workdir.as_deref().and_then(text);
            let folder = match folder {
                Some(folder) => resolve(folder, Some(&cwd), &cwd),
                None => normalize(&cwd),
            };
            shell(command, folder.as_deref(), &cwd)
        }
        Some(ToolRule::Browser {
            step,
            effect,
            address,
            page,
            ..
        }) => {
            let target = match step {
                BrowserStep::List | BrowserStep::Close => return listed(*effect),
                // A page a navigation opens shows a new title EVY does not know yet.
                BrowserStep::Navigate => address.as_deref().and_then(text).map(|a| (a, None)),
                // Only a step that names no page acts on the selected one.
                BrowserStep::Page => match page.as_deref().and_then(|name| arguments.get(name)) {
                    None => pages.page(None),
                    Some(id) => page_id(id).and_then(|id| pages.page(Some(id))),
                },
            };
            page_facts(*effect, target, subjects)
        }
        None => unresolved(Route::Api, Shown::Unknown),
    }
}

pub(crate) fn command<'a>(rule: Option<&ToolRule>, arguments: &'a Value) -> Option<&'a str> {
    match rule {
        Some(ToolRule::Shell { command, .. }) => arguments.get(command)?.as_str(),
        _ => None,
    }
}

pub(crate) fn unestablished(op: &super::policy::Operation) -> bool {
    let nature = op.resource().nature.as_deref();
    nature == Some(TOOL_FACTS.shell.unestablished.as_str())
        || nature == Some(TOOL_FACTS.browser.unestablished.as_str())
}

/// Nothing is established: assessed, it pauses.
fn unresolved(route: Route, shown: Shown) -> Derived {
    let facts = Facts {
        route,
        account: None,
        resource: Resource {
            nature: None,
            container: None,
            visibility: Visibility::Unknown,
            document: None,
            domain: None,
            scope: Scope::Single,
            names: Vec::new(),
        },
        effect: Effect::new(EffectKind::Unknown, None).expect("no terms"),
        destination: Destination::new(Place::Unknown, None).expect("no identity"),
        audience: Audience::Unknown,
        target_version: None,
    };
    Derived::of(facts, shown)
}

fn local(nature: &str, route: Route, document: Option<String>, effect: EffectKind) -> Facts {
    let destination = match effect {
        EffectKind::Read => Place::SameResource,
        _ => Place::Owner,
    };
    Facts {
        route,
        account: None,
        resource: Resource {
            nature: Some(nature.to_owned()),
            container: None,
            visibility: Visibility::Private,
            document,
            domain: None,
            scope: Scope::Single,
            names: Vec::new(),
        },
        effect: Effect::new(effect, None).expect("not a payment"),
        destination: Destination::new(destination, None).expect("no identity"),
        audience: Audience::None,
        target_version: None,
    }
}

fn file(effect: EffectKind, needs_existing: bool, observed: &Observation) -> Derived {
    let target = match observed {
        Observation::File(target) => target,
        Observation::Refused { why, shown } => {
            let shown = Shown::File {
                path: shown.clone(),
            };
            return Derived {
                refusal: Some(*why),
                ..unresolved(Route::File, shown)
            };
        }
        Observation::Unresolved { shown } => {
            let shown = Shown::File {
                path: shown.clone(),
            };
            return unresolved(Route::File, shown);
        }
    };
    let shown = Shown::File {
        path: target.path.clone(),
    };
    let mut facts = local(
        &TOOL_FACTS.files.nature,
        Route::File,
        Some(target.path.clone()),
        effect,
    );
    match &target.version {
        Some(Version::Sha256(version)) => {
            facts.target_version = Some(version.clone());
            if effect == EffectKind::Create {
                facts.effect = Effect::new(EffectKind::Edit, None).expect("not a payment");
            }
        }
        Some(Version::Missing) if needs_existing => return unresolved(Route::File, shown),
        Some(Version::Missing) | None => {}
    }
    Derived {
        target: Some(target.clone()),
        refusal: (target.protected).then_some(Denial::Protected),
        ..Derived::of(facts, shown)
    }
}

fn shell(command: &str, folder: Option<&str>, workspace: &str) -> Derived {
    let rules = &TOOL_FACTS.shell;
    let folder = folder
        .and_then(|f| resolve(f, None, workspace))
        .unwrap_or_else(|| normalize(workspace).unwrap_or_else(|| workspace.to_owned()));
    let plain = !command
        .chars()
        .any(|c| rules.special_characters.contains(c));
    let mut words = command.split(' ').filter(|w| !w.is_empty());
    let program = words.next();
    // Lexical only: every word but the program and its options is taken as a path. Shell syntax
    // can hide what a command touches, so it establishes nothing.
    let established = plain
        && inside(&folder, workspace)
        && words.all(|word| {
            word.starts_with(&rules.option_prefix)
                || resolve(word, Some(&folder), workspace).is_some_and(|p| inside(&p, workspace))
        });
    let read_only = plain && program.is_some_and(|p| rules.read_only.iter().any(|r| r == p));
    let effect = if read_only {
        EffectKind::Read
    } else {
        EffectKind::Run
    };
    let (nature, document) = if established {
        (&rules.nature, Some(folder.clone()))
    } else {
        (&rules.unestablished, None)
    };
    let shown = Shown::Command {
        command: command.to_owned(),
        folder,
    };
    Derived::of(local(nature, Route::Shell, document, effect), shown)
}

fn listed(effect: EffectKind) -> Derived {
    let facts = local(&TOOL_FACTS.browser.nature, Route::Browser, None, effect);
    Derived::of(facts, Shown::Unknown)
}

/// A step on the page at `address`, whose title is `title` when EVY knows it. Without an
/// `http`/`https` address nothing is established. With one, the page's site decides what it is:
/// the resource its subject maps to, or, while `subjects` has no answer for the site, nothing
/// established and a question for the local model.
fn page_facts(
    effect: EffectKind,
    target: Option<(&str, Option<&str>)>,
    subjects: &Subjects,
) -> Derived {
    let rules = &TOOL_FACTS.browser;
    let page = target.and_then(|(address, title)| {
        let (url, site) = web_page(address)?;
        Some((url, site, title))
    });
    let Some((page, site, title)) = page else {
        let facts = local(&rules.unestablished, Route::Browser, None, effect);
        return Derived::of(facts, Shown::Unknown);
    };
    let subject = subjects.get(&site);
    let nature = page_nature(rules, subject.map(String::as_str));
    let host = page.host_str().unwrap_or_default().to_ascii_lowercase();
    let mut facts = local(
        nature,
        Route::Browser,
        Some(format!("{host}{}", page.path())),
        effect,
    );
    // A grant given on a page holds for its site, as one given in any other account.
    facts.account = Some(site.clone());
    facts.resource.domain = Some(page.origin().ascii_serialization());
    let title = title.map(str::trim).filter(|t| !t.is_empty());
    facts.resource.names = std::iter::once(site.clone())
        .chain(title.map(str::to_owned))
        .collect();
    let query = subject.is_none().then(|| PageQuery {
        site: site.clone(),
        question: PageQuestion {
            address: asked_address(&page),
            title: title.map(str::to_owned),
        },
    });
    let shown = Shown::Page {
        site,
        url: page.as_str().to_owned(),
    };
    Derived {
        query,
        ..Derived::of(facts, shown)
    }
}

fn page_nature<'a>(rules: &'a BrowserRules, subject: Option<&str>) -> &'a str {
    (subject.and_then(|subject| rules.subjects.get(subject))).unwrap_or(&rules.unestablished)
}

/// The facts of a page step that waited for its site's subject, once the local model named it
/// `subject` (or the unknown word): only the page's nature changes.
pub(crate) fn named(facts: &Facts, subject: &str) -> Facts {
    let mut facts = facts.clone();
    facts.resource.nature = Some(page_nature(&TOOL_FACTS.browser, Some(subject)).to_owned());
    facts
}

fn web_page(address: &str) -> Option<(url::Url, String)> {
    let url = url::Url::parse(address.trim()).ok()?;
    (TOOL_FACTS.browser.schemes.iter())
        .any(|s| s == url.scheme())
        .then_some(())?;
    let site = site(&url)?;
    Some((url, site))
}

fn site(url: &url::Url) -> Option<String> {
    let host = url.host_str()?.to_ascii_lowercase();
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

/// The address the local model is shown: scheme, host, port and path, without credentials,
/// query or fragment.
fn asked_address(url: &url::Url) -> String {
    format!("{}{}", url.origin().ascii_serialization(), url.path())
}

#[cfg(feature = "test-support")]
pub(crate) fn page_question(address: &str) -> Option<(String, String)> {
    let (url, site) = web_page(address)?;
    Some((site, asked_address(&url)))
}

/// A page id: a non-negative integer, also when written as an integral number such as `2.0`
/// (the browser server reads it as a JavaScript number). Anything else names no page.
fn page_id(id: &Value) -> Option<u64> {
    id.as_u64().or_else(|| {
        let id = id.as_f64()?;
        // Every integer up to 2^53 is exact in a double.
        let exact = id >= 0.0 && id.fract() == 0.0 && id <= 9_007_199_254_740_992.0;
        exact.then_some(id as u64)
    })
}

/// The last address EVY knows for each page of one browser server, the title the server last
/// listed for it, and which page is selected. Addresses and titles stay here, in memory: `Debug`
/// shows counts only.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Pages {
    addresses: BTreeMap<u64, String>,
    titles: BTreeMap<u64, String>,
    selected: Option<u64>,
}

impl fmt::Debug for Pages {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pages")
            .field("known", &self.addresses.len())
            .finish_non_exhaustive()
    }
}

impl Pages {
    #[cfg(test)]
    pub(crate) fn address(&self, page: Option<u64>) -> Option<&str> {
        self.page(page).map(|(address, _)| address)
    }

    pub(crate) fn page(&self, page: Option<u64>) -> Option<(&str, Option<&str>)> {
        let page = page.or(self.selected)?;
        let address = self.addresses.get(&page)?;
        Some((address, self.titles.get(&page).map(String::as_str)))
    }

    /// The pages a listing step's `reply` says are open: `None` unless it is one whole,
    /// unambiguous listing.
    pub(crate) fn from_listing(reply: &str) -> Option<Pages> {
        page_list(&TOOL_FACTS.browser.page_list, reply)
    }
}

/// Every page a reply lists: `None` unless the reply holds exactly one listing whose every line
/// is a page, with no id twice and at most one selected.
fn page_list(format: &PageList, reply: &str) -> Option<Pages> {
    let is_heading = |line: &str| line.trim_end() == format.heading;
    let mut lines = reply.lines().skip_while(|line| !is_heading(line));
    lines.next()?;
    let mut listed: Vec<&str> = Vec::new();
    let mut after = Vec::new();
    for line in lines.by_ref() {
        if line.starts_with(&format.section_prefix) {
            after.push(line);
            break;
        }
        if !line.trim().is_empty() {
            listed.push(line);
        }
    }
    if after.into_iter().chain(lines).any(is_heading) {
        return None;
    }
    let mut pages = Pages::default();
    for line in listed {
        let (id, rest) = line.split_once(&format.separator)?;
        let id = id.trim().parse::<u64>().ok()?;
        let mut rest = rest.trim_end();
        // Labels after the address, last first; each value holds no space.
        for suffix in format.suffixes.iter().rev() {
            if let Some((before, value)) = rest.rsplit_once(suffix.as_str())
                && !value.contains(' ')
            {
                rest = before;
            }
        }
        if let Some(stripped) = rest.strip_suffix(format.selected.as_str()) {
            if pages.selected.replace(id).is_some() {
                return None;
            }
            rest = stripped;
        }
        let titled = rest
            .strip_suffix(format.address_close.as_str())
            .and_then(|rest| rest.rsplit_once(format.address_open.as_str()));
        let (title, address) = match titled {
            Some((title, address)) => (title.trim(), address),
            None => ("", rest),
        };
        if address.is_empty() || address.contains(' ') {
            return None;
        }
        if pages.addresses.insert(id, address.to_owned()).is_some() {
            return None;
        }
        if !title.is_empty() {
            pages.titles.insert(id, title.to_owned());
        }
    }
    Some(pages)
}

/// `path` resolved against `cwd` (or the workspace), lexically, as an absolute path. `None` when
/// it cannot be made absolute or climbs above the root.
fn resolve(path: &str, cwd: Option<&str>, workspace: &str) -> Option<String> {
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    if path.starts_with('/') {
        return normalize(path);
    }
    let base = cwd.filter(|c| c.starts_with('/')).unwrap_or(workspace);
    normalize(&format!("{base}/{path}"))
}

fn normalize(path: &str) -> Option<String> {
    if !path.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(format!("/{}", parts.join("/")))
}

/// Whether the resolved `path` is the workspace or beneath it (whole components only).
fn inside(path: &str, workspace: &str) -> bool {
    let Some(root) = normalize(workspace) else {
        return false;
    };
    path == root || root == "/" || path.starts_with(&format!("{root}/"))
}

/// Host fixtures' calls, shared by the tests that derive facts from them.
#[cfg(test)]
pub(crate) mod fixture {
    use std::sync::LazyLock;

    use serde::Deserialize;
    use serde_json::Value;

    use super::{Observation, PathContext, Subjects, Version, observe};
    use crate::engine::policy::TurnContext;
    use crate::runtime_names::RuntimeKind;

    /// The part of `config/fixtures/host/tool-facts.json` every test that derives facts shares.
    #[derive(Deserialize)]
    pub(crate) struct Context {
        pub(crate) workspace: String,
        pub(crate) subjects: Subjects,
        /// The tab list the browser server last printed, for steps on open pages.
        pub(crate) open_pages: String,
        pub(crate) turn: TurnContext,
        cases: Vec<Case>,
    }

    #[derive(Deserialize)]
    pub(crate) struct Case {
        name: String,
        pub(crate) runtime: RuntimeKind,
        pub(crate) request: Value,
    }

    pub(crate) static CONTEXT: LazyLock<Context> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/tool-facts.json"
        ))
        .unwrap()
    });

    /// The fixture's call `name`.
    pub(crate) fn request(name: &str) -> &'static Case {
        (CONTEXT.cases.iter())
            .find(|case| case.name == name)
            .unwrap_or_else(|| panic!("no call case {name}"))
    }

    /// A call in a host fixture: its tool and arguments, with the digest of the existing file it
    /// changes when there is one (the fixtures' workspace does not exist on disk).
    #[derive(Deserialize)]
    struct FixtureCall {
        tool: String,
        arguments: Value,
        #[serde(default)]
        observed_sha256: Option<String>,
    }

    impl FixtureCall {
        fn new(value: &Value) -> FixtureCall {
            serde_json::from_value(value.clone()).unwrap()
        }

        fn observed(&self, paths: &PathContext) -> Observation {
            let mut observed = observe(&self.tool, &self.arguments, paths);
            if let (Observation::File(target), Some(sha)) = (&mut observed, &self.observed_sha256) {
                target.version = Some(Version::Sha256(sha.clone()));
            }
            observed
        }
    }

    /// The fixture's workspace, which does not exist on disk, with no home and EVY's folder
    /// elsewhere.
    pub(super) fn fixture_paths(runtime: RuntimeKind) -> PathContext {
        let workspace = CONTEXT.workspace.as_str();
        PathContext {
            runtime,
            cwd: workspace.into(),
            workspace: workspace.into(),
            home: None,
            data: std::path::PathBuf::from(workspace).join(".evy-data-elsewhere"),
            max_bytes: u64::try_from(crate::config::limits::PACKAGED.tools.max_observed_bytes)
                .unwrap(),
        }
    }

    /// What a fixture call derives with `pages` open and `subjects` named.
    pub(crate) fn derived(
        runtime: RuntimeKind,
        request: &Value,
        pages: &super::Pages,
        subjects: &Subjects,
    ) -> super::Derived {
        let call = FixtureCall::new(request);
        let paths = fixture_paths(runtime);
        let observed = call.observed(&paths);
        super::derive(
            &paths,
            super::TOOL_FACTS.rule(runtime, &call.tool),
            &call.arguments,
            &observed,
            pages,
            subjects,
        )
    }
}

#[cfg(test)]
mod tests;
