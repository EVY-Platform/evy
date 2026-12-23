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
//! | Shell (`bash`, `terminal`) | The folder the command runs in and every other word of its text, each resolved as a path. With the folder and every word inside the runtime's workspace and no shell syntax, the resource is the workspace. A command that names a path outside it, or uses shell syntax that can hide what it touches, has a resource that is not established (the contract's `unestablished` resource, nothing sensitive claimed): it still runs, because Phase 1 does not isolate the shell. A program from the contract's read-only list with no shell syntax reads; any other command runs. The decision table then rates it like any other route. |
//! | Browser (the browser's own MCP server: `navigate_page`, `click`, `fill`, ...) | Each tool is a step: one that opens an address (the address is its argument), one that reads or acts on a page (the page is its argument, else the selected page), or one that only lists or closes pages. A page is the address the latest tab list the server printed gives it ([`Pages`]), and a page id that is not a whole number names none. With an `http`/`https` address the resource is that page, private to the owner (the browser is theirs and signed in), and its effect is the tool's. What the page is comes from its site's subject: the local model names it once per site from the address and the title ([`Subjects`], filled by the engine), and the contract's `subjects` map each subject to a resource of the decision table. Until a site's subject is known, and when the model cannot name it, nothing is established (the contract's `unestablished` resource, nothing sensitive claimed) and the step still runs. The site (host and port) is the operation's account, so a grant given on a page holds for that site only; the site and the page's title are its names, which the owner's request can name. With no known address nothing is established either: Phase 1 does not look inside the browser (redirects, pop-ups and what a script does are not seen). Listing and closing pages are routine. |
//! | Any other tool | Nothing is established: the operation pauses. |
//!
//! A command's words are resolved lexically (`.` and `..`). Only [`observe`] reads the file
//! system, and nothing names a category or a risk: [`super::policy::assess`] does that from the
//! facts.

mod observe;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::Value;

use super::intent::PageQuestion;
use super::policy::{
    Audience, Destination, Effect, EffectKind, Facts, Place, Resource, Route, Scope, Visibility,
};
use crate::contracts::fill;
use crate::runtime::RuntimeKind;
use crate::tools::permissions::Denial;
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
    pub own_tools: OwnTools,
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

/// How a runtime names a tool of EVY's own MCP server.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OwnTools {
    /// With `{server}` and `{tool}`, each with every character but ASCII letters and digits
    /// replaced by `separator`.
    pub name: String,
    pub separator: String,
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
    /// How each runtime resolves a path it is given.
    pub rules: BTreeMap<RuntimeKind, PathRules>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PathRules {
    /// Characters the runtime replaces in every path (Pi turns Unicode spaces into spaces): it
    /// would not act on a path with one as given.
    pub characters: Vec<char>,
    /// Sequences (compared in lower case) after which a read of a missing file tries another
    /// spelling (Pi: a narrow space before a meridiem, a curly apostrophe).
    pub missing_read: Vec<String>,
    /// A read of a missing file with a non-ASCII character also tries its decomposed form.
    pub missing_read_non_ascii: bool,
    /// A leading text the runtime drops from a path (Pi: `@`).
    pub strip_prefix: Option<String>,
    /// Any path but an absolute one is refused: the runtime resolves it against a folder EVY does
    /// not know (Hermes: the terminal's current one, which a `cd` changes).
    pub absolute_only: bool,
    /// The runtime removes `..` and the name before it from the text of a path, before it follows
    /// any link (Pi).
    pub lexical_parents: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ShellRules {
    /// What the workspace a command runs in is, as a decision table resource.
    pub nature: String,
    /// What a command touches when its text does not establish it, as a decision table resource.
    pub unestablished: String,
    /// Programs that only read, when every argument is a workspace path or an option.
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
}

/// The names the runtimes call the tools of EVY's own MCP server by.
pub(crate) static OWN_TOOLS: LazyLock<BTreeSet<String>> = LazyLock::new(|| {
    let own = &TOOL_FACTS.own_tools;
    let clean = |text: &str| -> String {
        (text.chars())
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_string()
                } else {
                    own.separator.clone()
                }
            })
            .collect()
    };
    let server = clean(&crate::contracts::MCP.server_name);
    (crate::contracts::MCP.tools.iter())
        .map(|tool| {
            fill(
                &own.name,
                &[("server", &server), ("tool", &clean(&tool.name))],
            )
        })
        .collect()
});

pub(crate) static TOOL_FACTS: LazyLock<ToolFacts> = LazyLock::new(|| {
    crate::config::defaults::embedded(
        "config/contracts/tool-facts.json",
        include_str!("../../../../config/contracts/tool-facts.json"),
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

/// The command line a call under `rule` with `arguments` runs, when it is a command.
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
#[expect(
    clippy::string_slice,
    reason = "every index comes from rfind or ends_with of a whole string, so it is a char boundary"
)]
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
            if let Some(at) = rest.rfind(suffix.as_str())
                && !rest[at + suffix.len()..].contains(' ')
            {
                rest = &rest[..at];
            }
        }
        if let Some(stripped) = rest.strip_suffix(format.selected.as_str()) {
            if pages.selected.replace(id).is_some() {
                return None;
            }
            rest = stripped;
        }
        let (title, address) = match rest.rfind(format.address_open.as_str()) {
            Some(at) if rest.ends_with(format.address_close.as_str()) => (
                rest[..at].trim(),
                &rest[at + format.address_open.len()..rest.len() - format.address_close.len()],
            ),
            _ => ("", rest),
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
    use crate::runtime::RuntimeKind;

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
mod tests {
    use super::fixture::{self, fixture_paths};
    use super::*;
    use crate::engine::policy::{AccessLabel, ActionLabel, Operation, Risk, TurnContext, assess};

    /// `config/fixtures/host/tool-facts.json`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        workspace: String,
        subjects: Subjects,
        /// The tab list the browser server last printed, for steps on open pages.
        open_pages: String,
        turn: TurnContext,
        cases: Vec<Case>,
        /// Calls through different routes and runtimes with one effect: assessed the same.
        equivalent: Vec<Vec<String>>,
        pages: PagesFixture,
        page_rulings: Vec<PageRuling>,
        other_site: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PageRuling {
        name: String,
        tool: String,
        arguments: Value,
        asks: Vec<crate::engine::policy::Kind>,
        remember: bool,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PagesFixture {
        #[allow(dead_code, reason = "documentation inside the fixture")]
        about: String,
        steps: Vec<PageStep>,
        selected: String,
        /// A list with every label the server adds, and a title holding parentheses.
        labelled: String,
        labelled_expect: BTreeMap<String, String>,
        labelled_title: String,
        labelled_subject: String,
        /// Replies of a listing step that are not one whole, unambiguous listing, by why.
        ambiguous: BTreeMap<String, String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PageStep {
        tool: String,
        #[allow(dead_code, reason = "the call the reply answered, as recorded")]
        arguments: Value,
        completed: bool,
        reply: String,
        expect: BTreeMap<String, String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Case {
        name: String,
        runtime: RuntimeKind,
        request: Value,
        expect: Expected,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Expected {
        access: AccessLabel,
        action: ActionLabel,
        risk: Option<Risk>,
        category: String,
        #[serde(default)]
        unestablished: bool,
        #[serde(default)]
        asks_subject: bool,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/tool-facts.json"
        ))
        .unwrap()
    });

    fn derived(case: &Case) -> Derived {
        let pages = page_list(&TOOL_FACTS.browser.page_list, &FX.open_pages).unwrap();
        let request = &case.request;
        fixture::derived(case.runtime, request, &pages, &FX.subjects)
    }

    #[test]
    fn tool_facts_contract_loads_and_names_known_resources() {
        let table = &*TOOL_FACTS;
        let known = |nature: &str| crate::contracts::PERMISSIONS.resources.contains_key(nature);
        assert!(known(&table.files.nature));
        assert!(known(&table.shell.nature));
        assert!(known(&table.shell.unestablished));
        assert_ne!(table.shell.nature, table.shell.unestablished);
        assert!(known(&table.browser.nature));
        assert!(known(&table.browser.unestablished));
        let subjects = &table.browser.subjects;
        assert_eq!(
            subjects.keys().cloned().collect::<BTreeSet<_>>(),
            crate::contracts::PAGE_SUBJECT.subjects()
        );
        let unknown = &crate::contracts::PERMISSIONS.vocabulary.unknown_category;
        for (subject, nature) in subjects {
            let rule = &crate::contracts::PERMISSIONS.resources[nature];
            if subject == unknown {
                assert_eq!(nature, &table.browser.unestablished);
            } else {
                assert_eq!(&rule.category, subject, "{subject}");
            }
        }
        for runtime in RuntimeKind::ALL {
            assert!(table.tools.contains_key(&runtime), "{runtime}");
        }
    }

    /// The runtimes' tool groups (`config/runtimes/native_tools.json`) and the tools EVY has
    /// facts for name the same tools: each group's tools have that group's route. The groups
    /// keep their own lists because the runtime's launch must not depend on the engine's facts
    /// and Pi's `defaultTools` keeps the groups' order.
    #[test]
    fn tool_facts_name_exactly_the_tools_the_groups_turn_on() {
        use crate::runtime::native_tools::{ToolGroup, tools};
        let names = |names: Vec<String>| names.into_iter().collect::<BTreeSet<_>>();
        let group_of = |rule: &ToolRule| match rule {
            ToolRule::File { .. } => ToolGroup::Files,
            ToolRule::Shell { .. } => ToolGroup::Shell,
            ToolRule::Browser { .. } => ToolGroup::Browser,
        };
        for runtime in RuntimeKind::ALL {
            for group in [ToolGroup::Files, ToolGroup::Shell] {
                let named = (TOOL_FACTS.tools[&runtime].iter())
                    .filter(|(_, rule)| group_of(rule) == group)
                    .map(|(tool, _)| tool.clone());
                assert_eq!(
                    names(tools(runtime, &[group])),
                    named.collect::<BTreeSet<_>>(),
                    "{runtime} {group:?}"
                );
            }
            assert_eq!(
                names(tools(runtime, &[ToolGroup::Browser])),
                TOOL_FACTS
                    .browser
                    .tools
                    .keys()
                    .cloned()
                    .collect::<BTreeSet<_>>(),
                "{runtime}"
            );
        }
    }

    #[test]
    fn tool_facts_each_call_assesses_as_expected() {
        assert!(!FX.cases.is_empty());
        for case in &FX.cases {
            let derived = derived(case);
            let op = Operation::new(
                case.name.as_str(),
                FX.turn.clone(),
                derived.facts.clone(),
                case.request["arguments"].clone(),
            )
            .unwrap();
            let assessment = assess(&op);
            let expect = &case.expect;
            assert_eq!(assessment.access, expect.access, "{}", case.name);
            assert_eq!(assessment.action, expect.action, "{}", case.name);
            assert_eq!(assessment.risk, expect.risk, "{}", case.name);
            assert_eq!(
                assessment.category.as_str(),
                expect.category,
                "{}",
                case.name
            );
            assert_eq!(unestablished(&op), expect.unestablished, "{}", case.name);
            assert_eq!(
                derived.query.is_some(),
                expect.asks_subject,
                "{}",
                case.name
            );
            if derived.facts.route == Route::Browser && matches!(derived.shown, Shown::Page { .. })
            {
                let site = op.account().expect("a page's site is its account");
                assert_eq!(op.resource().names.first().map(String::as_str), Some(site));
            } else if expect.unestablished {
                assert_eq!(op.resource().document, None, "{}", case.name);
                let shown = match derived.facts.route {
                    Route::Browser => matches!(derived.shown, Shown::Unknown),
                    _ => matches!(derived.shown, Shown::Command { .. }),
                };
                assert!(shown, "{}", case.name);
            }
        }
    }

    /// What a call of the browser's `tool` derives.
    fn browser_step(
        paths: &PathContext,
        tool: &str,
        arguments: &Value,
        pages: &Pages,
        subjects: &Subjects,
    ) -> Derived {
        let no_file = Observation::Unresolved {
            shown: String::new(),
        };
        let rule = TOOL_FACTS.rule(paths.runtime, tool);
        derive(paths, rule, arguments, &no_file, pages, subjects)
    }

    fn known(pages: &Pages) -> BTreeMap<String, String> {
        (pages.addresses.iter())
            .map(|(id, address)| (id.to_string(), address.clone()))
            .collect()
    }

    #[test]
    fn tool_facts_page_addresses_follow_real_chrome_replies() {
        let table = &*TOOL_FACTS;
        let fx = &FX.pages;
        for runtime in RuntimeKind::ALL {
            let mut pages = Pages::default();
            let step_on = |pages: &Pages, page: u64| {
                browser_step(
                    &fixture_paths(runtime),
                    "mcp__chrome_devtools__click",
                    &serde_json::json!({"pageId": page, "uid": "1_4"}),
                    pages,
                    &Subjects::new(),
                )
            };
            for step in &fx.steps {
                let tool = format!("mcp__chrome_devtools__{}", step.tool);
                if let Some(ToolRule::Browser {
                    lists_pages: true, ..
                }) = table.rule(runtime, &tool)
                {
                    pages = (step.completed)
                        .then(|| Pages::from_listing(&step.reply))
                        .flatten()
                        .unwrap_or_default();
                }
                assert_eq!(known(&pages), step.expect, "{runtime} {tool}");
            }
            assert_eq!(
                pages.selected.map(|id| id.to_string()),
                Some(fx.selected.clone())
            );
            let open = step_on(&pages, 3);
            assert_eq!(
                open.facts.resource.nature.as_deref(),
                Some(table.browser.unestablished.as_str())
            );
            assert!(matches!(open.shown, Shown::Page { .. }));
            let address = pages.address(Some(3)).unwrap();
            let query = open.query.expect("the site is not named yet");
            assert_eq!(Some(&query.site), open.facts.account.as_ref());
            assert_eq!(query.question.address, address);
            let closed = step_on(&pages, 2);
            assert_eq!(
                closed.facts.resource.nature.as_deref(),
                Some(table.browser.unestablished.as_str())
            );
            assert_eq!(pages.address(None), pages.address(Some(3)));
        }
    }

    /// A listing is believed only when it is one whole, unambiguous listing.
    #[test]
    fn tool_facts_a_listing_is_believed_only_when_whole() {
        assert!(Pages::from_listing(&FX.pages.labelled).is_some());
        for (why, reply) in &FX.pages.ambiguous {
            assert_eq!(Pages::from_listing(reply), None, "{why}");
        }
    }

    #[test]
    fn tool_facts_a_tab_list_reads_past_titles_and_labels() {
        let table = &*TOOL_FACTS;
        let fx = &FX.pages;
        let listed = page_list(&table.browser.page_list, &fx.labelled).unwrap();
        assert_eq!(known(&listed), fx.labelled_expect);
        assert_eq!(listed.selected, Some(4));
        assert!(
            page_list(
                &table.browser.page_list,
                "Successfully hovered over the element"
            )
            .is_none()
        );
        let (address, title) = listed.page(None).unwrap();
        assert_eq!(title, Some(fx.labelled_title.as_str()));

        let paths = fixture_paths(RuntimeKind::Pi);
        let step = |subjects: &Subjects| {
            browser_step(
                &paths,
                "mcp__chrome_devtools__take_snapshot",
                &serde_json::json!({}),
                &listed,
                subjects,
            )
        };
        let asked = step(&Subjects::new()).query.unwrap();
        let url = url::Url::parse(address).unwrap();
        assert!(url.query().is_some());
        assert_eq!(
            asked.question,
            PageQuestion {
                address: asked_address(&url),
                title: Some(fx.labelled_title.clone()),
            }
        );
        assert!(!asked.question.address.contains(url.query().unwrap()));

        let subjects = Subjects::from([(asked.site.clone(), fx.labelled_subject.clone())]);
        let named = step(&subjects);
        assert!(named.query.is_none());
        assert_eq!(
            named.facts.resource.nature.as_ref(),
            table.browser.subjects.get(&fx.labelled_subject)
        );
        assert_eq!(named.facts.account.as_ref(), Some(&asked.site));
        assert_eq!(
            named.facts.resource.names,
            vec![asked.site, fx.labelled_title.clone()]
        );
        assert!(!format!("{listed:?}").contains(&fx.labelled_title));
    }

    #[test]
    fn tool_facts_equivalent_effects_assess_identically() {
        assert!(!FX.equivalent.is_empty());
        for group in &FX.equivalent {
            let assessed: Vec<_> = group
                .iter()
                .map(|name| {
                    let case = FX.cases.iter().find(|c| &c.name == name).unwrap();
                    let derived = derived(case);
                    let op =
                        Operation::new(name.as_str(), FX.turn.clone(), derived.facts, Value::Null)
                            .unwrap();
                    assess(&op)
                })
                .collect();
            assert!(assessed.windows(2).all(|w| w[0] == w[1]), "{group:?}");
        }
    }

    #[test]
    fn tool_facts_page_subjects_rule_as_the_decision_table_says() {
        use crate::engine::policy::{Coverage, Decision, Grant, Joined, Selector, decide_check};
        let table = &*TOOL_FACTS;
        let pages = page_list(&table.browser.page_list, &FX.open_pages).unwrap();
        assert!(!FX.page_rulings.is_empty());
        for runtime in RuntimeKind::ALL {
            for ruling in &FX.page_rulings {
                let name = format!("{runtime} {}", ruling.name);
                let paths = fixture_paths(runtime);
                let derive_on = |arguments: &Value| {
                    let derived =
                        browser_step(&paths, &ruling.tool, arguments, &pages, &FX.subjects);
                    assert!(derived.query.is_none(), "{name}");
                    let turn = TurnContext {
                        runtime,
                        ..FX.turn.clone()
                    };
                    Operation::new(name.as_str(), turn, derived.facts, arguments.clone()).unwrap()
                };
                let op = derive_on(&ruling.arguments);
                let assessment = assess(&op);
                let ruled =
                    decide_check(&op, &Joined::table(&assessment), &Coverage::none(&op), &[]);
                let checks = match ruled.decision {
                    Decision::Proceed => Vec::new(),
                    Decision::Ask(checks) => checks,
                    other => panic!("{name}: {other:?}"),
                };
                let kinds: Vec<_> = checks.iter().map(|c| c.kind).collect();
                assert_eq!(kinds, ruling.asks, "{name}");
                assert!(
                    checks.iter().all(|c| c.remember == ruling.remember),
                    "{name}"
                );
                if !ruling.remember {
                    continue;
                }
                let grants: Vec<Grant> = (checks.iter())
                    .map(|check| Grant {
                        owner: op.owner().to_owned(),
                        host: op.host().to_owned(),
                        account: op.account().map(str::to_owned),
                        category: check.category.clone(),
                        kind: check.kind,
                        selector: op.resource().domain.clone().map(Selector::Domain),
                        operation: (check.kind == crate::engine::policy::Kind::Action)
                            .then(|| op.effect().kind()),
                        revoked: false,
                    })
                    .collect();
                let again = decide_check(
                    &op,
                    &Joined::table(&assessment),
                    &Coverage::none(&op),
                    &grants,
                );
                assert!(matches!(again.decision, Decision::Proceed), "{name}");
                let mut moved = ruling.arguments.clone();
                let mut url = url::Url::parse(moved["url"].as_str().unwrap()).unwrap();
                url.set_host(Some(&FX.other_site)).unwrap();
                moved["url"] = url.as_str().into();
                let elsewhere = {
                    let mut subjects = FX.subjects.clone();
                    let site = site(&url).unwrap();
                    let subject = FX.subjects[op.account().unwrap()].clone();
                    subjects.insert(site, subject);
                    let derived = browser_step(&paths, &ruling.tool, &moved, &pages, &subjects);
                    Operation::new(name.as_str(), op.context().clone(), derived.facts, moved)
                        .unwrap()
                };
                let assessed = assess(&elsewhere);
                let there = decide_check(
                    &elsewhere,
                    &Joined::table(&assessed),
                    &Coverage::none(&elsewhere),
                    &grants,
                );
                assert!(matches!(there.decision, Decision::Ask(_)), "{name}");
            }
        }
    }

    #[test]
    fn tool_facts_paths_resolve_lexically_inside_the_workspace_only() {
        let ws = FX.workspace.as_str();
        let inner = format!("{ws}/notes/a.txt");
        assert_eq!(
            resolve("notes/a.txt", None, ws).as_deref(),
            Some(inner.as_str())
        );
        assert_eq!(
            resolve("../x/../notes/./a.txt", Some(&format!("{ws}/notes")), ws).as_deref(),
            Some(inner.as_str())
        );
        let escape = resolve("../etc/passwd", None, ws).unwrap();
        assert!(!inside(&escape, ws));
        assert_eq!(resolve("../../etc/passwd", None, ws), None);
        // A sibling whose name starts with the workspace's is outside it.
        assert!(!inside(&format!("{ws}-other/a"), ws));
        assert!(inside(ws, ws));
        assert_eq!(normalize("/.."), None);
    }

    /// The path helpers over generated paths whose segments may be empty, `.`, `..` or any run of
    /// characters but `/` (spaces, dots, other Unicode). Sizes and the name pattern are
    /// `paths` in `config/fixtures/host/properties.json`.
    mod properties {
        use proptest::prelude::*;

        use super::super::{inside, normalize, resolve};
        use super::{Deserialize, LazyLock};

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Sizes {
            cases: u32,
            /// A segment that names something (filtered to exclude `.` and `..`).
            name: String,
            /// Most segments in a generated path.
            segments: usize,
            /// Most names a climbing path starts with.
            plain: usize,
            /// Most `..` a climbing path adds beyond one per name.
            extra_climbs: usize,
        }

        static PX: LazyLock<Sizes> = LazyLock::new(|| {
            let all: serde_json::Value = serde_json::from_str(include_str!(
                "../../../../config/fixtures/host/properties.json"
            ))
            .unwrap();
            serde_json::from_value(all["paths"].clone()).unwrap()
        });

        fn name() -> impl Strategy<Value = String> {
            proptest::string::string_regex(&PX.name)
                .unwrap()
                .prop_filter("a name, not a step", |s| s != "." && s != "..")
        }

        fn segment() -> impl Strategy<Value = String> {
            prop_oneof![
                Just(String::new()),
                Just(".".to_owned()),
                Just("..".to_owned()),
                name(),
            ]
        }

        fn absolute() -> impl Strategy<Value = String> {
            prop::collection::vec(segment(), 0..=PX.segments)
                .prop_map(|parts| format!("/{}", parts.join("/")))
        }

        fn path() -> impl Strategy<Value = String> {
            let relative =
                prop::collection::vec(segment(), 0..=PX.segments).prop_map(|parts| parts.join("/"));
            prop_oneof![absolute(), relative]
        }

        fn components(path: &str) -> Vec<&str> {
            path.split('/').filter(|part| !part.is_empty()).collect()
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(PX.cases))]

            #[test]
            fn normalize_is_idempotent_and_clean(path in path()) {
                if let Some(once) = normalize(&path) {
                    let names = components(&once);
                    prop_assert!(names.iter().all(|part| *part != "." && *part != ".."));
                    prop_assert_eq!(&once, &format!("/{}", names.join("/")));
                    prop_assert_eq!(normalize(&once), Some(once.clone()));
                }
            }

            #[test]
            fn normalize_drops_steps_and_cancels_a_name_and_its_parent(
                path in absolute(),
                name in name(),
            ) {
                if !path.split('/').any(|part| part == "..") {
                    let names: Vec<&str> =
                        components(&path).into_iter().filter(|part| *part != ".").collect();
                    prop_assert_eq!(normalize(&path), Some(format!("/{}", names.join("/"))));
                }
                prop_assert_eq!(normalize(&format!("{path}/{name}/..")), normalize(&path));
            }

            #[test]
            fn inside_means_under_the_normalised_workspace(
                path in path(),
                cwd in proptest::option::of(path()),
                workspace in path(),
            ) {
                let Some(resolved) = resolve(&path, cwd.as_deref(), &workspace) else {
                    return Ok(());
                };
                prop_assert_eq!(normalize(&resolved), Some(resolved.clone()));
                let under = normalize(&workspace)
                    .is_some_and(|root| components(&resolved).starts_with(&components(&root)));
                prop_assert_eq!(inside(&resolved, &workspace), under);
            }

            #[test]
            fn climbing_past_the_names_leaves_the_workspace(
                names in prop::collection::vec(name(), 0..=PX.plain),
                extra in 1..=PX.extra_climbs,
                workspace in absolute(),
            ) {
                prop_assume!(normalize(&workspace).as_deref() != Some("/"));
                let climbs = vec![".."; names.len() + extra];
                let path = names
                    .iter()
                    .map(String::as_str)
                    .chain(climbs)
                    .collect::<Vec<_>>()
                    .join("/");
                let resolved = resolve(&path, None, &workspace);
                prop_assert!(
                    resolved.as_deref().is_none_or(|p| !inside(p, &workspace)),
                    "{path:?} in {workspace:?} resolved to {resolved:?}"
                );
            }
        }
    }
}
