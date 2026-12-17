//! From a native tool call to policy facts: what a runtime's gate reported (its own tool name,
//! the resolved arguments and the directory they resolve against) becomes the [`Facts`] the
//! decision table assesses.
//!
//! The mapping is a resource, `config/contracts/tool-facts.json`, so both runtimes are described
//! the same way and an equivalent effect through another route builds the same facts:
//!
//! | Route | Facts |
//! | --- | --- |
//! | File (`read`, `write`, `edit`; `read_file`, `search_files`, `write_file`, `patch`) | The path resolved against the call's directory. Inside the runtime's workspace it is an ordinary EVY workspace file; anywhere else nothing is established, so the operation pauses. A change records the target version the gate put on the arguments: the digest of an existing file, which makes a write an edit, or a report that the file is new. Any other shape establishes nothing. |
//! | Shell (`bash`, `terminal`) | The folder the command runs in and every other word of its text, each resolved as a path. With the folder and every word inside the runtime's workspace and no shell syntax, the resource is the workspace. A command that names a path outside it, or uses shell syntax that can hide what it touches, has a resource that is not established (the contract's `unestablished` resource, nothing sensitive claimed): it still runs, because Phase 1 does not isolate the shell. A program from the contract's read-only list with no shell syntax reads; any other command runs. The decision table then rates it like any other route. |
//! | Browser (the browser's own MCP server: `navigate_page`, `click`, `evaluate_script`, ...) | Each tool is a step: one that opens an address (the address is its argument), one that reads or acts on a page (the page is its argument, else the selected page), or one that only lists or closes pages. A page is the last address EVY knows for it: from the call that opened it, and from the tab list the server prints in its replies ([`Pages`]). With an `http`/`https` address the resource is that page, private to the owner (the browser is theirs and signed in), and its effect is the tool's. What the page is comes from its site's subject: the local model names it once per site from the address and the title ([`Subjects`], filled by the engine), and the contract's `subjects` map each subject to a resource of the decision table. Until a site's subject is known, and when the model cannot name it, nothing is established (the contract's `unestablished` resource, nothing sensitive claimed) and the step still runs. The site (host and port) is the operation's account, so a grant given on a page holds for that site only; the site and the page's title are its names, which the owner's request can name. With no known address nothing is established either: Phase 1 does not look inside the browser (redirects, pop-ups and what a script does are not seen). Listing and closing pages are routine. |
//! | Any other tool | Nothing is established: the operation pauses. |
//!
//! Paths are resolved lexically (`.` and `..`), as the runtime will see them; the gates enforce
//! confinement at execution as well. Nothing here reads the file system, and nothing names a
//! category or a risk: [`super::policy::assess`] does that from the facts.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::Value;

use super::intent::PageQuestion;
use super::policy::{
    Audience, Destination, Effect, EffectKind, Facts, Place, Resource, Route, Scope, Visibility,
};
use crate::runtime::RuntimeKind;
use crate::tools::permissions::PreflightRequest;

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
    /// The reason words the engine answers a gate with, besides the decision table's.
    pub reasons: Reasons,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "route", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ToolRule {
    File {
        effect: EffectKind,
        /// The argument holding the path.
        path: String,
        /// The path when the argument is absent (a search of the current directory).
        default_path: Option<String>,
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

/// What a browser tool does with pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BrowserStep {
    /// Opens an address, in a page or a new one.
    Navigate,
    /// Reads or acts on one page.
    Page,
    /// Lists the pages.
    List,
    /// Closes a page.
    Close,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileRules {
    /// What a file inside the runtime's workspace is, as a decision table resource.
    pub nature: String,
    /// The argument the gate sets to the target file's version.
    pub target: String,
    /// Whether that file exists.
    pub exists: String,
    /// The existing file's digest, or null when it does not exist.
    pub version: String,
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reasons {
    pub declined: String,
    pub expired: String,
    pub cancelled: String,
    pub withdrawn: String,
    pub too_many_questions: String,
    pub unknown_operation: String,
    pub wrong_permit: String,
    pub store_unavailable: String,
    pub no_active_turn: String,
}

impl ToolFacts {
    /// `runtime`'s rule for `tool`: its own built-in tool, else a browser server's tool.
    fn rule(&self, runtime: RuntimeKind, tool: &str) -> Option<&ToolRule> {
        (self.tools.get(&runtime).and_then(|tools| tools.get(tool)))
            .or_else(|| self.browser.tools.get(tool))
    }
}

pub(crate) static TOOL_FACTS: LazyLock<ToolFacts> = LazyLock::new(|| {
    crate::config::defaults::embedded(
        "config/contracts/tool-facts.json",
        include_str!("../../../../config/contracts/tool-facts.json"),
    )
});

/// What the owner is shown about an operation, besides its details.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Shown {
    /// A file in the workspace, or a path outside it.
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
    /// Nothing could be established.
    Unknown,
}

/// One native tool call, as facts and as what the owner would be shown.
#[derive(Clone)]
pub(crate) struct Derived {
    pub facts: Facts,
    pub shown: Shown,
    /// A page on a site whose subject EVY does not know yet: what to ask the local model.
    pub query: Option<PageQuery>,
}

/// What the local model is asked about one page, and the site its answer is kept for.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PageQuery {
    pub site: String,
    pub question: PageQuestion,
}

/// Each site's subject, as the local model named it, for the life of the host process.
pub(crate) type Subjects = HashMap<String, String>;

/// Payloads and paths stay out of logs.
impl fmt::Debug for Derived {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Derived")
            .field("route", &self.facts.route)
            .finish_non_exhaustive()
    }
}

/// Facts for `request` from `runtime`, whose workspace is `workspace` as the runtime sees it,
/// whose browser's pages are last known as `pages`, and whose sites' subjects are `subjects`.
pub(crate) fn derive(
    runtime: RuntimeKind,
    request: &PreflightRequest,
    workspace: &str,
    pages: &Pages,
    subjects: &Subjects,
) -> Derived {
    let rule = TOOL_FACTS.rule(runtime, &request.tool);
    let text = |name: &str| request.arguments.get(name).and_then(Value::as_str);
    match rule {
        Some(ToolRule::File {
            effect,
            path,
            default_path,
        }) => {
            let Some(path) = text(path).or(default_path.as_deref()) else {
                return unresolved(Route::File, Shown::Unknown);
            };
            file(
                runtime,
                *effect,
                path,
                request.cwd.as_deref(),
                workspace,
                &request.arguments,
            )
        }
        Some(ToolRule::Shell { command, workdir }) => {
            let Some(command) = text(command) else {
                return unresolved(Route::Shell, Shown::Unknown);
            };
            let folder = workdir.as_deref().and_then(text).or(request.cwd.as_deref());
            shell(command, folder, workspace)
        }
        Some(ToolRule::Browser {
            step,
            effect,
            address,
            page,
            ..
        }) => {
            let page_id = page
                .as_deref()
                .and_then(|name| page_id(&request.arguments, name));
            let target = match step {
                BrowserStep::List | BrowserStep::Close => return listed(*effect),
                // A page a navigation opens shows a new title EVY does not know yet.
                BrowserStep::Navigate => address.as_deref().and_then(text).map(|a| (a, None)),
                BrowserStep::Page => pages.page(page_id),
            };
            page_facts(*effect, target, subjects)
        }
        None => unresolved(Route::Api, Shown::Unknown),
    }
}

/// The browser tools whose reply lists the open pages.
pub(crate) fn reply_tools() -> Vec<String> {
    (TOOL_FACTS.browser.tools.iter())
        .filter(|(_, rule)| {
            matches!(
                rule,
                ToolRule::Browser {
                    lists_pages: true,
                    ..
                }
            )
        })
        .map(|(tool, _)| tool.clone())
        .collect()
}

/// A command whose text, or a browser step whose page, established nothing about what it touches.
pub(crate) fn unestablished(op: &super::policy::Operation) -> bool {
    let nature = op.resource().nature.as_deref();
    nature == Some(TOOL_FACTS.shell.unestablished.as_str())
        || nature == Some(TOOL_FACTS.browser.unestablished.as_str())
}

/// Nothing is established: assessed, it pauses.
fn unresolved(route: Route, shown: Shown) -> Derived {
    Derived {
        query: None,
        facts: Facts {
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
        },
        shown,
    }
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

/// What the gate reported about the file a change would write.
enum TargetReport {
    /// The gate reported that the file does not exist.
    New,
    /// The digest of the existing file.
    Existing(String),
    /// A target version that is not the gate's shape, so nothing is established.
    Invalid,
}

/// The gate's target version, and only that object. A version named somewhere else in the
/// arguments is not it.
fn target_report(arguments: &Value) -> TargetReport {
    let files = &TOOL_FACTS.files;
    let Some(value) = arguments.get(&files.target) else {
        return TargetReport::Invalid;
    };
    let Some(object) = value.as_object() else {
        return TargetReport::Invalid;
    };
    if object.len() != 2 {
        return TargetReport::Invalid;
    }
    let exists = object.get(&files.exists).and_then(Value::as_bool);
    let version = object.get(&files.version);
    match (exists, version) {
        (Some(false), Some(Value::Null)) => TargetReport::New,
        (Some(true), Some(Value::String(sha))) if !sha.is_empty() => {
            TargetReport::Existing(sha.clone())
        }
        _ => TargetReport::Invalid,
    }
}

fn file(
    runtime: RuntimeKind,
    effect: EffectKind,
    path: &str,
    cwd: Option<&str>,
    workspace: &str,
    arguments: &Value,
) -> Derived {
    let resolved = resolve(path, cwd, workspace);
    let shown = Shown::File {
        path: resolved.clone().unwrap_or_else(|| path.to_owned()),
    };
    let Some(resolved) = resolved.filter(|p| inside(p, workspace)) else {
        // Outside the workspace nothing is known about it.
        return unresolved(Route::File, shown);
    };
    let mut facts = local(
        &TOOL_FACTS.files.nature,
        Route::File,
        Some(resolved),
        effect,
    );
    if effect != EffectKind::Read {
        match target_report(arguments) {
            TargetReport::Existing(version) => {
                facts.target_version = Some(version);
                if effect == EffectKind::Create {
                    facts.effect = Effect::new(EffectKind::Edit, None).expect("not a payment");
                }
            }
            TargetReport::New if runtime == RuntimeKind::Pi && effect == EffectKind::Edit => {
                return unresolved(Route::File, shown);
            }
            TargetReport::New => {}
            TargetReport::Invalid => return unresolved(Route::File, shown),
        }
    }
    Derived {
        facts,
        shown,
        query: None,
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
    Derived {
        facts: local(nature, Route::Shell, document, effect),
        shown: Shown::Command {
            command: command.to_owned(),
            folder,
        },
        query: None,
    }
}

/// A step that only lists or closes the owner's pages: nothing of a page is read or changed.
fn listed(effect: EffectKind) -> Derived {
    Derived {
        facts: local(&TOOL_FACTS.browser.nature, Route::Browser, None, effect),
        shown: Shown::Unknown,
        query: None,
    }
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
        return Derived {
            facts: local(&rules.unestablished, Route::Browser, None, effect),
            shown: Shown::Unknown,
            query: None,
        };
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
    Derived {
        facts,
        shown: Shown::Page {
            site,
            url: page.as_str().to_owned(),
        },
        query,
    }
}

/// The decision table resource a page whose site is about `subject` is; not established when
/// the subject is not known.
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

/// `address` as a web page (an `http`/`https` address) and its site. `None` for any other address.
fn web_page(address: &str) -> Option<(url::Url, String)> {
    let url = url::Url::parse(address.trim()).ok()?;
    (TOOL_FACTS.browser.schemes.iter())
        .any(|s| s == url.scheme())
        .then_some(())?;
    let site = site(&url)?;
    Some((url, site))
}

/// A page's site: its host, lowercased, with the port when the address names one.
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

/// The site and the address the local model would be shown for `address`, as the engine asks.
/// `None` for an address that is not a web page.
pub(crate) fn page_question(address: &str) -> Option<(String, String)> {
    let (url, site) = web_page(address)?;
    Some((site, asked_address(&url)))
}

/// A page id argument: a whole number, as the server takes it.
fn page_id(arguments: &Value, name: &str) -> Option<u64> {
    arguments.get(name).and_then(Value::as_u64)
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
    /// The address of `page`, else of the selected page.
    #[cfg(test)]
    pub(crate) fn address(&self, page: Option<u64>) -> Option<&str> {
        self.page(page).map(|(address, _)| address)
    }

    /// The address and, when listed, the title of `page`, else of the selected page.
    pub(crate) fn page(&self, page: Option<u64>) -> Option<(&str, Option<&str>)> {
        let page = page.or(self.selected)?;
        let address = self.addresses.get(&page)?;
        Some((address, self.titles.get(&page).map(String::as_str)))
    }

    /// Learns from a browser step of `runtime`'s `tool` with `arguments`: the address a
    /// completed navigation opened, then every page its `reply` lists. Any other tool, or a
    /// reply without a list, leaves the rest as it was.
    pub(crate) fn learn(
        &mut self,
        runtime: RuntimeKind,
        tool: &str,
        arguments: &Value,
        completed: bool,
        reply: Option<&str>,
    ) {
        let rule = TOOL_FACTS.rule(runtime, tool);
        let Some(ToolRule::Browser {
            step,
            address,
            page,
            lists_pages,
            ..
        }) = rule
        else {
            return;
        };
        if completed && *step == BrowserStep::Navigate {
            let opened = address
                .as_deref()
                .and_then(|name| arguments.get(name))
                .and_then(Value::as_str);
            // A step that names no page opens a new one, whose id only the list below has.
            let at = page
                .as_deref()
                .and_then(|name| page_id(arguments, name).or(self.selected));
            if let (Some(opened), Some(at)) = (opened, at) {
                self.addresses.insert(at, opened.to_owned());
                // The old title was the old address's.
                self.titles.remove(&at);
            }
        }
        if *lists_pages
            && let Some(listed) = reply.and_then(|r| page_list(&TOOL_FACTS.browser.page_list, r))
        {
            *self = listed;
        }
    }
}

/// Every page a reply lists, or `None` when it lists none.
#[expect(
    clippy::string_slice,
    reason = "every index comes from rfind or ends_with of a whole string, so it is a char boundary"
)]
fn page_list(format: &PageList, reply: &str) -> Option<Pages> {
    let mut lines = reply
        .lines()
        .skip_while(|line| line.trim_end() != format.heading);
    lines.next()?;
    let mut pages = Pages::default();
    for line in lines.take_while(|line| !line.starts_with(&format.section_prefix)) {
        let Some((id, rest)) = line.split_once(&format.separator) else {
            continue;
        };
        let Ok(id) = id.trim().parse::<u64>() else {
            continue;
        };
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
            pages.selected = Some(id);
            rest = stripped;
        }
        let (title, address) = match rest.rfind(format.address_open.as_str()) {
            Some(at) if rest.ends_with(format.address_close.as_str()) => (
                rest[..at].trim(),
                &rest[at + format.address_open.len()..rest.len() - format.address_close.len()],
            ),
            _ => ("", rest),
        };
        if !address.is_empty() && !address.contains(' ') {
            pages.addresses.insert(id, address.to_owned());
            if !title.is_empty() {
                pages.titles.insert(id, title.to_owned());
            }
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

/// An absolute path without `.`, `..` or repeated separators.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::policy::{AccessLabel, ActionLabel, Operation, Risk, TurnContext, assess};

    /// `config/fixtures/host/tool-facts.json`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        workspace: String,
        /// The subjects the local model named for some sites.
        subjects: Subjects,
        /// The tab list the browser server last printed, for steps on open pages.
        open_pages: String,
        turn: TurnContext,
        cases: Vec<Case>,
        /// Calls through different routes and runtimes with one effect: assessed the same.
        equivalent: Vec<Vec<String>>,
        pages: PagesFixture,
        /// Browser steps by subject, and what the owner is asked, on either runtime.
        page_rulings: Vec<PageRuling>,
        /// A site no grant was given on.
        other_site: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PageRuling {
        name: String,
        tool: String,
        arguments: Value,
        asks: Vec<crate::engine::policy::Kind>,
        /// Whether the owner may remember the answer for the site.
        remember: bool,
    }

    /// Real Chrome server replies, and the addresses EVY knows after each.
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
        /// The selected labelled page's title, and a subject for its site.
        labelled_title: String,
        labelled_subject: String,
        /// A navigation whose reply lists no pages.
        navigation: Navigated,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Navigated {
        arguments: Value,
        page: u64,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PageStep {
        tool: String,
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
        /// A command or page whose resource is not established.
        #[serde(default)]
        unestablished: bool,
        /// A page on a site whose subject the local model is to be asked for.
        #[serde(default)]
        asks_subject: bool,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/tool-facts.json"
        ))
        .unwrap()
    });

    fn request(value: &Value) -> PreflightRequest {
        serde_json::from_value(value.clone()).unwrap()
    }

    fn derived(case: &Case) -> Derived {
        let table = &*TOOL_FACTS;
        let pages = page_list(&table.browser.page_list, &FX.open_pages).unwrap();
        derive(
            case.runtime,
            &request(&case.request),
            &FX.workspace,
            &pages,
            &FX.subjects,
        )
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
        assert!(!reply_tools().is_empty());
        // Every word the local model may answer stands for a resource of its own category; the
        // unknown word stands for nothing established.
        let subjects = &table.browser.subjects;
        assert_eq!(
            subjects
                .keys()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>(),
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
                // A page's grants and names are its site's.
                let site = op.account().expect("a page's site is its account");
                assert_eq!(op.resource().names.first().map(String::as_str), Some(site));
            } else if expect.unestablished {
                // Nothing about an outside path is claimed: not even where it is.
                assert_eq!(op.resource().document, None, "{}", case.name);
                let shown = match derived.facts.route {
                    Route::Browser => matches!(derived.shown, Shown::Unknown),
                    _ => matches!(derived.shown, Shown::Command { .. }),
                };
                assert!(shown, "{}", case.name);
            }
        }
    }

    fn known(pages: &Pages) -> BTreeMap<String, String> {
        (pages.addresses.iter())
            .map(|(id, address)| (id.to_string(), address.clone()))
            .collect()
    }

    /// Each page's address follows the navigation that opened it and the tab list in the
    /// server's replies; a step on a page then has that page's facts.
    #[test]
    fn tool_facts_page_addresses_follow_real_chrome_replies() {
        let table = &*TOOL_FACTS;
        let fx = &FX.pages;
        for runtime in RuntimeKind::ALL {
            let mut pages = Pages::default();
            let step_on = |pages: &Pages, page: u64| {
                let call = serde_json::json!({
                    "session_id": "session-1",
                    "tool_call_id": "call-1",
                    "tool": "mcp__chrome_devtools__click",
                    "arguments": {"pageId": page, "uid": "1_4"},
                });
                derive(
                    runtime,
                    &request(&call),
                    &FX.workspace,
                    pages,
                    &Subjects::new(),
                )
            };
            for step in &fx.steps {
                let tool = format!("mcp__chrome_devtools__{}", step.tool);
                let arguments = &step.arguments;
                pages.learn(runtime, &tool, arguments, step.completed, Some(&step.reply));
                assert_eq!(known(&pages), step.expect, "{runtime} {tool}");
            }
            assert_eq!(
                pages.selected.map(|id| id.to_string()),
                Some(fx.selected.clone())
            );
            // An open page is the page at its address, on a site whose subject the local model
            // is asked for; a closed one is not known.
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
            // No page named: the selected one.
            assert_eq!(pages.address(None), pages.address(Some(3)));
        }
    }

    /// A navigation that has not completed teaches nothing; one without a list still names its
    /// page's new address.
    #[test]
    fn tool_facts_a_navigation_learns_its_address_once_completed() {
        let tool = "mcp__chrome_devtools__navigate_page";
        let navigation = &FX.pages.navigation;
        let (arguments, page) = (&navigation.arguments, Some(navigation.page));
        let address = arguments["url"].as_str().unwrap();
        let mut pages = Pages::default();
        pages.learn(RuntimeKind::Pi, tool, arguments, false, None);
        assert_eq!(pages.address(page), None);
        pages.learn(RuntimeKind::Pi, tool, arguments, true, None);
        assert_eq!(pages.address(page), Some(address));
        // A tool that is not the browser's teaches nothing.
        let other = navigation.page + 1;
        pages.learn(
            RuntimeKind::Pi,
            "bash",
            arguments,
            true,
            Some(&FX.pages.labelled),
        );
        assert_eq!(pages.address(Some(other)), None);
        assert!(!format!("{pages:?}").contains(address));
    }

    #[test]
    fn tool_facts_a_tab_list_reads_past_titles_and_labels() {
        let table = &*TOOL_FACTS;
        let fx = &FX.pages;
        let listed = page_list(&table.browser.page_list, &fx.labelled).unwrap();
        assert_eq!(known(&listed), fx.labelled_expect);
        assert_eq!(listed.selected, Some(4));
        assert!(page_list(&table.browser.page_list, "Script ran on page").is_none());
        let (address, title) = listed.page(None).unwrap();
        assert_eq!(title, Some(fx.labelled_title.as_str()));

        // The selected page's site is named from its address, without the query, and its title.
        let call = serde_json::json!({
            "session_id": "session-1",
            "tool_call_id": "call-1",
            "tool": "mcp__chrome_devtools__take_snapshot",
            "arguments": {},
        });
        let step = |subjects: &Subjects| {
            derive(
                RuntimeKind::Pi,
                &request(&call),
                &FX.workspace,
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

        // Once named, the step is a page of that subject on that site, named by site and title.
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

        // A navigation gives a page a new address: its old title is not kept.
        let mut moved = listed.clone();
        moved.learn(
            RuntimeKind::Pi,
            "mcp__chrome_devtools__navigate_page",
            &serde_json::json!({"pageId": 4, "type": "url", "url": fx.navigation.arguments["url"]}),
            true,
            None,
        );
        assert_eq!(moved.page(Some(4)).unwrap().1, None);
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

    /// Replayed for both runtimes: an ordinary page asks nothing; reading a protected page asks
    /// for access and acting on it for the action, by the decision table; high risk is asked
    /// each time and a lower one may be remembered for its site, and only there.
    #[test]
    fn tool_facts_page_subjects_rule_as_the_decision_table_says() {
        use crate::engine::policy::{Coverage, Decision, Grant, Joined, Selector, decide_gate};
        let table = &*TOOL_FACTS;
        let pages = page_list(&table.browser.page_list, &FX.open_pages).unwrap();
        assert!(!FX.page_rulings.is_empty());
        for runtime in RuntimeKind::ALL {
            for ruling in &FX.page_rulings {
                let name = format!("{runtime} {}", ruling.name);
                let derive_on = |arguments: &Value| {
                    let call = serde_json::json!({
                        "session_id": "session-1",
                        "tool_call_id": "call-1",
                        "tool": ruling.tool,
                        "arguments": arguments,
                    });
                    let derived = derive(
                        runtime,
                        &request(&call),
                        &FX.workspace,
                        &pages,
                        &FX.subjects,
                    );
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
                    decide_gate(&op, &Joined::table(&assessment), &Coverage::none(&op), &[]);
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
                // Remembered on this site: the same step goes ahead; on another site it asks.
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
                let again = decide_gate(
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
                    let call = serde_json::json!({
                        "session_id": "session-1",
                        "tool_call_id": "call-1",
                        "tool": ruling.tool,
                        "arguments": moved,
                    });
                    let derived =
                        derive(runtime, &request(&call), &FX.workspace, &pages, &subjects);
                    Operation::new(name.as_str(), op.context().clone(), derived.facts, moved)
                        .unwrap()
                };
                let assessed = assess(&elsewhere);
                let there = decide_gate(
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
        // Above the root nothing is established.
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

            /// A normalised path is `/` and its names, nothing else, and normalising it again
            /// changes nothing.
            #[test]
            fn normalize_is_idempotent_and_clean(path in path()) {
                if let Some(once) = normalize(&path) {
                    let names = components(&once);
                    prop_assert!(names.iter().all(|part| *part != "." && *part != ".."));
                    prop_assert_eq!(&once, &format!("/{}", names.join("/")));
                    prop_assert_eq!(normalize(&once), Some(once.clone()));
                }
            }

            /// Without `..`, normalising an absolute path only drops empty and `.` segments;
            /// a name followed by `..` cancels out.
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

            /// A path resolves to a normalised one, and it is inside the workspace exactly when
            /// the normalised workspace's components are a prefix of its own (under `/`, always).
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

            /// `k` names followed by more than `k` `..` climb out of any workspace but `/`.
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
