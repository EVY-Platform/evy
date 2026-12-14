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
//! | Browser | Only what the gate observed counts. A public page is routine; a signed-in page, or a redirect or pop-up to a protected origin, is private; a form submission is an action whose recipients and charge are effect facts. Without observations the step pauses, except the steps the contract marks local (closing a tab, filling a field). |
//! | Any other tool | Nothing is established: the operation pauses. |
//!
//! Paths are resolved lexically (`.` and `..`), as the runtime will see them; the gates enforce
//! confinement at execution as well. Nothing here reads the file system, and nothing names a
//! category or a risk: [`super::policy::assess`] does that from the facts.

use std::collections::BTreeMap;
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
        /// The step has no effect beyond EVY's own browser (closing a tab, filling a field).
        local: bool,
    },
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
    /// What a page anyone can read is.
    pub public_nature: String,
    /// What a page shown to a signed-in account is, unless its origin is listed.
    pub signed_in_nature: String,
    /// Host (and its subdomains) → what its pages are.
    pub protected_origins: BTreeMap<String, String>,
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

/// Facts for `request` from `runtime`, whose workspace is `workspace` as the runtime sees it.
pub(crate) fn derive(runtime: RuntimeKind, request: &PreflightRequest, workspace: &str) -> Derived {
    derive_with(&TOOL_FACTS, runtime, request, workspace)
}

pub(crate) fn derive_with(
    table: &ToolFacts,
    runtime: RuntimeKind,
    request: &PreflightRequest,
    workspace: &str,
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
        Some(ToolRule::Browser { local }) => {
            let observed = (request.observed.as_ref()).and_then(|o| o.browser.as_ref());
            match observed {
                Some(observed) => browser(table, observed),
                None if *local => local_browser(table),
                None => unresolved(Route::Browser, Shown::Unknown),
            }
        }
        None => unresolved(Route::Api, Shown::Unknown),
    }
}

/// A command whose text established nothing about what it touches.
pub(crate) fn unestablished(op: &super::policy::Operation) -> bool {
    op.resource().nature.as_deref() == Some(TOOL_FACTS.shell.unestablished.as_str())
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

/// A step that stays inside EVY's own browser.
fn local_browser(table: &ToolFacts) -> Derived {
    let mut facts = local(
        &table.browser.public_nature,
        Route::Browser,
        None,
        EffectKind::Read,
    );
    facts.resource.visibility = Visibility::Public;
    Derived {
        facts,
        shown: Shown::Unknown,
    }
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
    let protected = (rules.protected_origins.iter())
        .filter(|(origin, _)| host == **origin || host.ends_with(&format!(".{origin}")))
        .max_by_key(|(origin, _)| origin.len())
        .map(|(_, nature)| nature.clone());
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
                assert!(
                    matches!(derived.shown, Shown::Command { .. }),
                    "{}",
                    case.name
                );
            }
        }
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
