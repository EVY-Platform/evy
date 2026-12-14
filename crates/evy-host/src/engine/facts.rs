//! From a native tool call to policy facts: what a runtime's gate reported (its own tool name,
//! the resolved arguments, the directory they resolve against and what it observed) becomes the
//! [`Facts`] the decision table assesses.
//!
//! The mapping is a resource, `config/contracts/tool-facts.json`, so both runtimes are described
//! the same way and an equivalent effect through another route builds the same facts:
//!
//! | Route | Facts |
//! | --- | --- |
//! | File (`read`, `write`, `edit`; `read_file`, `search_files`, `write_file`, `patch`) | The path resolved against the call's directory. Inside the runtime's workspace it is an ordinary EVY workspace file; anywhere else nothing is established, so the operation pauses. A change records the target version the gate put on the arguments: the digest of an existing file, which makes a write an edit, or a report that the file is new. Any other shape establishes nothing. |
//! | Shell (`bash`, `terminal`) | The folder the command runs in and every other word of its text, each resolved as a path. With the folder and every word inside the runtime's workspace and no shell syntax, the resource is the workspace. A command that names a path outside it, or uses shell syntax that can hide what it touches, has a resource that is not established (the contract's `unestablished` resource, nothing sensitive claimed): it still runs, because Phase 1 does not isolate the shell. A program from the contract's read-only list with no shell syntax reads; any other command runs. The decision table then rates it like any other route. |
//! | Browser (the browser's own MCP server: `navigate_page`, `click`, `evaluate_script`, ...) | Each tool is a step: one that opens an address (the address is its argument), one that reads or acts on a page (the page is its argument, else the selected page), or one that only lists or closes pages. A page is the last address EVY knows for it: from the call that opened it, and from the tab list the server prints in its replies ([`Pages`]). With an `http`/`https` address the resource is that page (the contract's `nature`, or the protected origin's), private to the owner, since the browser is theirs and signed in; its effect is the tool's. With no known address nothing is established (the contract's `unestablished` resource, nothing sensitive claimed): the step still runs, like a command, because Phase 1 does not look inside the browser (redirects, pop-ups and what a script does are not seen). Listing and closing pages are routine. |
//! | Browser, observed | A report of what a browser observed (`observed.browser`), when a caller sends one: a public page is routine; a signed-in page, or a redirect or pop-up to a protected origin, is private; a form submission is an action whose recipients and charge are effect facts. No gate sends one in Phase 1. |
//! | Any other tool | Nothing is established: the operation pauses. |
//!
//! Paths are resolved lexically (`.` and `..`), as the runtime will see them; the gates enforce
//! confinement at execution as well. Nothing here reads the file system, and nothing names a
//! category or a risk: [`super::policy::assess`] does that from the facts.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::Value;

use super::policy::{
    Amount, Audience, Destination, Effect, EffectKind, Facts, Place, Resource, Route, Scope, Terms,
    Visibility,
};
use crate::runtime::RuntimeKind;
use crate::tools::permissions::{BrowserObserved, Navigation, PreflightRequest};

/// `config/contracts/tool-facts.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ToolFacts {
    /// The authenticated owner of a local desktop host.
    pub owner: String,
    /// Each runtime's native tools, by the runtime's own name.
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
    pub schemes: Vec<String>,
    /// What a page at a known address is, unless its origin is listed.
    pub nature: String,
    /// What a step touches when EVY knows no address for its page, as a decision table resource.
    pub unestablished: String,
    /// Observed: what a page anyone can read is.
    pub public_nature: String,
    /// Observed: what a page shown to a signed-in account is, unless its origin is listed.
    pub signed_in_nature: String,
    pub page_list: PageList,
    /// Host (and its subdomains) → what its pages are.
    pub protected_origins: BTreeMap<String, String>,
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
    /// A web page.
    Page {
        site: String,
        url: String,
    },
    /// A form submission, with who receives it.
    Form {
        site: String,
        receiver: String,
        recipients: Vec<String>,
    },
    Payment {
        site: String,
        receiver: String,
        terms: Terms,
    },
    /// Nothing could be established.
    Unknown,
}

/// One native tool call, as facts and as what the owner would be shown.
#[derive(Clone)]
pub(crate) struct Derived {
    pub facts: Facts,
    pub shown: Shown,
}

/// Payloads and paths stay out of logs.
impl std::fmt::Debug for Derived {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Derived")
            .field("route", &self.facts.route)
            .finish_non_exhaustive()
    }
}

/// Facts for `request` from `runtime`, whose workspace is `workspace` as the runtime sees it, and
/// whose browser's pages are last known as `pages`.
pub(crate) fn derive(
    runtime: RuntimeKind,
    request: &PreflightRequest,
    workspace: &str,
    pages: &Pages,
) -> Derived {
    derive_with(&TOOL_FACTS, runtime, request, workspace, pages)
}

pub(crate) fn derive_with(
    table: &ToolFacts,
    runtime: RuntimeKind,
    request: &PreflightRequest,
    workspace: &str,
    pages: &Pages,
) -> Derived {
    let rule = table
        .tools
        .get(&runtime)
        .and_then(|tools| tools.get(&request.tool));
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
                table,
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
            shell(table, command, folder, workspace)
        }
        Some(ToolRule::Browser {
            step,
            effect,
            address,
            page,
            ..
        }) => {
            let observed = (request.observed.as_ref()).and_then(|o| o.browser.as_ref());
            if let Some(observed) = observed {
                return browser(table, observed);
            }
            let page_id = page
                .as_deref()
                .and_then(|name| page_id(&request.arguments, name));
            let target = match step {
                BrowserStep::List | BrowserStep::Close => return listed(table, *effect),
                BrowserStep::Navigate => address.as_deref().and_then(text),
                BrowserStep::Page => pages.address(page_id),
            };
            page_facts(table, *effect, target)
        }
        None => unresolved(Route::Api, Shown::Unknown),
    }
}

/// Whether `tool` is one of `runtime`'s browser tools.
pub(crate) fn is_browser_tool(runtime: RuntimeKind, tool: &str) -> bool {
    matches!(
        TOOL_FACTS
            .tools
            .get(&runtime)
            .and_then(|tools| tools.get(tool)),
        Some(ToolRule::Browser { .. })
    )
}

/// `runtime`'s browser tools whose reply lists the open pages.
pub(crate) fn reply_tools(runtime: RuntimeKind) -> Vec<String> {
    (TOOL_FACTS.tools.get(&runtime).into_iter().flatten())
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
        facts: Facts {
            route,
            account: None,
            resource: Resource {
                nature: None,
                container: None,
                visibility: Visibility::Unknown,
                document: None,
                domain: None,
                form_receiver: None,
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
            form_receiver: None,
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
fn target_report(table: &ToolFacts, arguments: &Value) -> TargetReport {
    let files = &table.files;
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
    table: &ToolFacts,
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
    let mut facts = local(&table.files.nature, Route::File, Some(resolved), effect);
    if effect != EffectKind::Read {
        match target_report(table, arguments) {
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
    Derived { facts, shown }
}

fn shell(table: &ToolFacts, command: &str, folder: Option<&str>, workspace: &str) -> Derived {
    let rules = &table.shell;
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
    }
}

/// A step that only lists or closes the owner's pages: nothing of a page is read or changed.
fn listed(table: &ToolFacts, effect: EffectKind) -> Derived {
    Derived {
        facts: local(&table.browser.nature, Route::Browser, None, effect),
        shown: Shown::Unknown,
    }
}

/// A step on the page at `address`. Without an `http`/`https` address nothing is established.
fn page_facts(table: &ToolFacts, effect: EffectKind, address: Option<&str>) -> Derived {
    let rules = &table.browser;
    let page = address
        .and_then(|a| url::Url::parse(a.trim()).ok())
        .filter(|u| rules.schemes.iter().any(|s| s == u.scheme()))
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()).map(|h| (u, h)));
    let Some((page, host)) = page else {
        return Derived {
            facts: local(&rules.unestablished, Route::Browser, None, effect),
            shown: Shown::Unknown,
        };
    };
    let nature = protected(rules, &host).unwrap_or_else(|| rules.nature.clone());
    let site = page.origin().ascii_serialization();
    let mut facts = local(
        &nature,
        Route::Browser,
        Some(format!("{host}{}", page.path())),
        effect,
    );
    facts.resource.domain = Some(site.clone());
    Derived {
        facts,
        shown: Shown::Page {
            site,
            url: page.as_str().to_owned(),
        },
    }
}

/// What a listed origin's pages are, the longest match first.
fn protected(rules: &BrowserRules, host: &str) -> Option<String> {
    (rules.protected_origins.iter())
        .filter(|(origin, _)| host == **origin || host.ends_with(&format!(".{origin}")))
        .max_by_key(|(origin, _)| origin.len())
        .map(|(_, nature)| nature.clone())
}

/// A page id argument: a whole number, as the server takes it.
fn page_id(arguments: &Value, name: &str) -> Option<u64> {
    arguments.get(name).and_then(Value::as_u64)
}

/// The last address EVY knows for each page of one browser server, and which page is selected.
/// Addresses stay here, in memory: `Debug` shows counts only.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Pages {
    addresses: BTreeMap<u64, String>,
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
    pub(crate) fn address(&self, page: Option<u64>) -> Option<&str> {
        let page = page.or(self.selected)?;
        self.addresses.get(&page).map(String::as_str)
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
        self.learn_with(&TOOL_FACTS, runtime, tool, arguments, completed, reply);
    }

    fn learn_with(
        &mut self,
        table: &ToolFacts,
        runtime: RuntimeKind,
        tool: &str,
        arguments: &Value,
        completed: bool,
        reply: Option<&str>,
    ) {
        let rule = table.tools.get(&runtime).and_then(|tools| tools.get(tool));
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
            }
        }
        if *lists_pages
            && let Some(listed) = reply.and_then(|r| page_list(&table.browser.page_list, r))
        {
            *self = listed;
        }
    }
}

/// Every page a reply lists, or `None` when it lists none.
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
        let address = match rest.rfind(format.address_open.as_str()) {
            Some(at) if rest.ends_with(format.address_close.as_str()) => {
                &rest[at + format.address_open.len()..rest.len() - format.address_close.len()]
            }
            _ => rest,
        };
        if !address.is_empty() && !address.contains(' ') {
            pages.addresses.insert(id, address.to_owned());
        }
    }
    Some(pages)
}

fn browser(table: &ToolFacts, observed: &BrowserObserved) -> Derived {
    let rules = &table.browser;
    let page = observed
        .final_url
        .as_deref()
        .and_then(|u| url::Url::parse(u).ok())
        .filter(|u| rules.schemes.iter().any(|s| s == u.scheme()));
    let Some((page, host)) =
        page.and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()).map(|h| (u, h)))
    else {
        return unresolved(Route::Browser, Shown::Unknown);
    };
    let site = page.origin().ascii_serialization();
    let url = page.as_str().to_owned();
    let protected = protected(rules, &host);
    let followed = matches!(
        observed.navigation,
        Some(Navigation::Redirect | Navigation::Popup)
    );
    let visibility = match observed.authenticated {
        Some(true) => Visibility::Private,
        Some(false) if protected.is_some() && followed => Visibility::Private,
        Some(false) => Visibility::Public,
        None => Visibility::Unknown,
    };
    let nature = protected.unwrap_or_else(|| match visibility {
        Visibility::Private => rules.signed_in_nature.clone(),
        _ => rules.public_nature.clone(),
    });
    // A domain identifies a site, not the signed-in principal. Legacy grants keyed
    // to the host alone must not cover either a new account or an unidentified one.
    let account = observed
        .account_id
        .as_deref()
        .filter(|id| observed.authenticated == Some(true) && !id.trim().is_empty())
        .map(|id| format!("{site}/{id}"));
    let resource = Resource {
        nature: Some(nature),
        container: None,
        visibility,
        document: Some(format!("{host}{}", page.path())),
        domain: Some(site.clone()),
        form_receiver: None,
        scope: Scope::Single,
        names: Vec::new(),
    };

    let mut facts = Facts {
        route: Route::Browser,
        account,
        resource,
        effect: Effect::new(EffectKind::Read, None).expect("not a payment"),
        destination: Destination::new(Place::SameResource, None).expect("no identity"),
        audience: Audience::None,
        target_version: None,
    };
    let Some(form) = &observed.form else {
        return Derived {
            facts,
            shown: Shown::Page { site, url },
        };
    };
    let receiver = url::Url::parse(&form.action)
        .ok()
        .filter(|u| u.host_str().is_some() && rules.schemes.iter().any(|s| s == u.scheme()))
        .map(|u| u.origin().ascii_serialization());
    let Some(receiver) = receiver else {
        return unresolved(Route::Browser, Shown::Unknown);
    };
    facts.resource.form_receiver = Some(receiver.clone());
    let recipients: Vec<String> = (form.recipients.iter())
        .map(|field| field.value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .collect();
    let shown = if let Some(charge) = &form.charge {
        let terms = Amount::parse(&charge.amount).map(|amount| Terms {
            amount,
            currency: charge.currency.trim().to_ascii_uppercase(),
            recurrence: charge.recurrence,
        });
        let Some(terms) = terms else {
            return unresolved(Route::Browser, Shown::Unknown);
        };
        facts.effect = Effect::new(EffectKind::Pay, Some(terms.clone())).expect("a payment");
        facts.destination =
            Destination::new(Place::External, Some(receiver.clone())).expect("an identity");
        facts.audience = Audience::Provider;
        Shown::Payment {
            site,
            receiver,
            terms,
        }
    } else if recipients.is_empty() {
        facts.effect = Effect::new(EffectKind::Submit, None).expect("not a payment");
        facts.destination =
            Destination::new(Place::External, Some(receiver.clone())).expect("an identity");
        facts.audience = Audience::Provider;
        Shown::Form {
            site,
            receiver,
            recipients: Vec::new(),
        }
    } else {
        facts.effect = Effect::new(EffectKind::Submit, None).expect("not a payment");
        let identity = recipients.join(", ");
        facts.destination = Destination::new(Place::External, Some(identity)).expect("an identity");
        facts.audience = Audience::New;
        Shown::Form {
            site,
            receiver,
            recipients,
        }
    };
    Derived { facts, shown }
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
        /// A table with a protected origin, as a deployment could list one.
        protected_origins: BTreeMap<String, String>,
        turn: TurnContext,
        cases: Vec<Case>,
        /// Calls through different routes and runtimes with one effect: assessed the same.
        equivalent: Vec<Vec<String>>,
        pages: PagesFixture,
    }

    /// Real Chrome server replies, and the addresses EVY knows after each.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PagesFixture {
        #[allow(dead_code)]
        about: String,
        steps: Vec<PageStep>,
        selected: String,
        /// A list with every label the server adds, and a title holding parentheses.
        labelled: String,
        labelled_expect: BTreeMap<String, String>,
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
        /// A command whose resource its text does not establish.
        #[serde(default)]
        unestablished: bool,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/tool-facts.json"
        ))
        .unwrap()
    });

    fn table() -> ToolFacts {
        let mut table: ToolFacts = crate::config::defaults::embedded(
            "config/contracts/tool-facts.json",
            include_str!("../../../../config/contracts/tool-facts.json"),
        );
        table.browser.protected_origins = FX.protected_origins.clone();
        table
    }

    fn request(value: &Value) -> PreflightRequest {
        serde_json::from_value(value.clone()).unwrap()
    }

    fn derived(case: &Case) -> Derived {
        derive_with(
            &table(),
            case.runtime,
            &request(&case.request),
            &FX.workspace,
            &Pages::default(),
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
        assert!(known(&table.browser.public_nature));
        assert!(known(&table.browser.nature));
        assert!(known(&table.browser.unestablished));
        assert!(table.browser.protected_origins.is_empty());
        for runtime in RuntimeKind::ALL {
            assert!(!reply_tools(runtime).is_empty(), "{runtime}");
        }
        assert!(known(&table.browser.signed_in_nature));
        for nature in table.browser.protected_origins.values() {
            assert!(known(nature), "{nature}");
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
            if expect.unestablished {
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
        let table = table();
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
                derive_with(&table, runtime, &request(&call), &FX.workspace, pages)
            };
            for step in &fx.steps {
                let tool = format!("mcp__chrome_devtools__{}", step.tool);
                let arguments = &step.arguments;
                pages.learn_with(
                    &table,
                    runtime,
                    &tool,
                    arguments,
                    step.completed,
                    Some(&step.reply),
                );
                assert_eq!(known(&pages), step.expect, "{runtime} {tool}");
            }
            assert_eq!(
                pages.selected.map(|id| id.to_string()),
                Some(fx.selected.clone())
            );
            // An open page is the page at its address; a closed one is not known.
            let open = step_on(&pages, 3);
            assert_eq!(
                open.facts.resource.nature.as_deref(),
                Some(table.browser.nature.as_str())
            );
            assert!(matches!(open.shown, Shown::Page { .. }));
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
        let table = table();
        let tool = "mcp__chrome_devtools__navigate_page";
        let navigation = &FX.pages.navigation;
        let (arguments, page) = (&navigation.arguments, Some(navigation.page));
        let address = arguments["url"].as_str().unwrap();
        let mut pages = Pages::default();
        pages.learn_with(&table, RuntimeKind::Pi, tool, arguments, false, None);
        assert_eq!(pages.address(page), None);
        pages.learn_with(&table, RuntimeKind::Pi, tool, arguments, true, None);
        assert_eq!(pages.address(page), Some(address));
        // A tool that is not the browser's teaches nothing.
        let other = navigation.page + 1;
        pages.learn_with(
            &table,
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
        let listed = page_list(&table().browser.page_list, &FX.pages.labelled).unwrap();
        assert_eq!(known(&listed), FX.pages.labelled_expect);
        assert_eq!(listed.selected, Some(4));
        assert!(page_list(&table().browser.page_list, "Script ran on page").is_none());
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
}
