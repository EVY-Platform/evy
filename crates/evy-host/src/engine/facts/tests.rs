use super::fixture::{self, fixture_paths};
use super::*;
use crate::engine::policy::table::{AccessLabel, ActionLabel, Risk};
use crate::engine::policy::{Operation, TurnContext, assess};
use evy_contracts::PREFLIGHT;
use evy_contracts::runtime_names::RuntimeKind;

/// `config/fixtures/host/tool-facts.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    workspace: String,
    subjects: Subjects,
    /// The result of the latest listing step, for steps on open pages.
    open_pages: Value,
    turn: TurnContext,
    cases: Vec<Case>,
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
    asks: Vec<crate::engine::policy::table::Kind>,
    remember: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PagesFixture {
    #[serde(rename = "about")]
    _about: String,
    steps: Vec<PageStep>,
    selected: String,
    /// A result with every field the server adds, and a title holding parentheses.
    labelled: Value,
    labelled_expect: BTreeMap<String, String>,
    labelled_title: String,
    labelled_subject: String,
    /// A real reply for a page opened in a context whose name reads as another address, wrapped
    /// as Hermes reports it.
    crafted: Crafted,
    /// Results of a listing step that are not one whole, unambiguous listing, by why.
    ambiguous: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Crafted {
    result: Value,
    page: u64,
    site: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageStep {
    tool: String,
    /// The call the reply answered, as recorded.
    #[serde(rename = "arguments")]
    _arguments: Value,
    completed: bool,
    /// The result as the hook reports it.
    reply: Value,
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
        "../../../../../config/fixtures/host/tool-facts.json"
    ))
    .unwrap()
});

fn listed(result: &Value) -> Pages {
    Pages::from_listing(&result.to_string()).expect("a whole listing")
}

fn derived(case: &Case) -> Derived {
    let pages = listed(&FX.open_pages);
    let request = &case.request;
    fixture::derived(case.runtime, request, &pages, &FX.subjects)
}

/// The runtimes' tool groups (`config/runtimes/native_tools.json`) and the tools EVY has
/// facts for name the same tools: each group's tools have that group's route. The groups
/// keep their own lists because the runtime's launch must not depend on the engine's facts
/// and Pi's `defaultTools` keeps the groups' order.
#[test]
fn tool_facts_name_exactly_the_tools_the_groups_turn_on() {
    use crate::runtime::native_tools::tools;
    use evy_contracts::runtime_names::ToolGroup;
    let names = |names: Vec<String>| names.into_iter().collect::<BTreeSet<_>>();
    let group_of = |rule: &ToolRule| match rule {
        ToolRule::File { .. } => Some(ToolGroup::Files),
        ToolRule::Shell { .. } => Some(ToolGroup::Shell),
        ToolRule::Browser { .. } => Some(ToolGroup::Browser),
        ToolRule::Notes { .. } | ToolRule::Account(_) => None,
    };
    for runtime in RuntimeKind::ALL {
        for group in [ToolGroup::Files, ToolGroup::Shell] {
            let named = (TOOL_FACTS.tools[&runtime].iter())
                .filter(|(_, rule)| group_of(rule) == Some(group))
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
        if derived.facts.route == Route::Browser && matches!(derived.shown, Shown::Page { .. }) {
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

/// The question whether to repeat a change of my notes names its text, never the id of a note.
#[test]
fn tool_facts_a_change_of_a_note_is_asked_about_in_its_own_words() {
    for (name, words) in [
        ("a new note", "notes_create Taxes"),
        ("adding to a note", "notes_append Pay by Friday"),
        ("reading a note", "notes_read"),
    ] {
        let case = FX.cases.iter().find(|case| case.name == name).unwrap();
        let tool = case.request["tool"].as_str().unwrap();
        let shown = derived(case).shown;
        assert_eq!(
            crate::engine::recover_state::step_words(tool, &shown),
            words
        );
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
    let known = Known {
        observed: &no_file,
        pages,
        subjects,
        account: None,
    };
    derive(paths, rule, arguments, &known)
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
                    .then(|| Pages::from_listing(&step.reply.to_string()))
                    .flatten()
                    .unwrap_or_default();
            }
            assert_eq!(known(&pages), step.expect, "{runtime} {tool}");
        }
        assert_eq!(
            pages.selected.map(|id| id.to_string()),
            Some(fx.selected.clone())
        );
        let open = step_on(&pages, 4);
        assert_eq!(
            open.facts.resource.nature.as_deref(),
            Some(table.browser.unestablished.as_str())
        );
        assert!(matches!(open.shown, Shown::Page { .. }));
        let address = pages.address(Some(4)).unwrap();
        let query = open.query.expect("the site is not named yet");
        assert_eq!(Some(&query.site), open.facts.account.as_ref());
        assert_eq!(query.question.address, address);
        let closed = step_on(&pages, 2);
        assert_eq!(
            closed.facts.resource.nature.as_deref(),
            Some(table.browser.unestablished.as_str())
        );
        assert_eq!(pages.address(None), pages.address(Some(4)));
    }
}

#[test]
fn tool_facts_a_listing_is_believed_only_when_whole() {
    for (why, reply) in &FX.pages.ambiguous {
        assert_eq!(Pages::from_listing(&reply.to_string()), None, "{why}");
    }
}

/// Pi's hook puts a server's structured content in this field, and its own suite holds it to that.
#[test]
fn tool_facts_a_listing_is_read_from_the_contracts_field() {
    let field = PREFLIGHT.report.structured_content.as_str();
    let listing = serde_json::json!({ field: { "pages": [] } });
    assert_eq!(listed(&listing), Pages::default());
}

#[test]
fn tool_facts_a_page_is_named_by_its_own_address_and_title() {
    let table = &*TOOL_FACTS;
    let fx = &FX.pages;
    let listed = listed(&fx.labelled);
    assert_eq!(known(&listed), fx.labelled_expect);
    assert_eq!(listed.selected, Some(4));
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

/// The name the model gives a page's isolated context, and the server's display text that shows
/// it, never decide which site the page is on.
#[test]
fn tool_facts_a_crafted_context_name_does_not_move_a_page_to_another_site() {
    let crafted = &FX.pages.crafted;
    let pages = listed(&crafted.result);
    for runtime in RuntimeKind::ALL {
        for arguments in [
            serde_json::json!({"pageId": crafted.page}),
            serde_json::json!({}),
        ] {
            let step = browser_step(
                &fixture_paths(runtime),
                "mcp__chrome_devtools__take_snapshot",
                &arguments,
                &pages,
                &Subjects::new(),
            );
            assert_eq!(step.facts.account.as_ref(), Some(&crafted.site));
            assert_eq!(step.query.expect("not named yet").site, crafted.site);
        }
    }
}

#[test]
fn tool_facts_page_subjects_rule_as_the_decision_table_says() {
    use crate::engine::policy::{Coverage, Decision, Grant, Joined, Selector, decide_check};
    let pages = listed(&FX.open_pages);
    assert!(!FX.page_rulings.is_empty());
    for runtime in RuntimeKind::ALL {
        for ruling in &FX.page_rulings {
            let name = format!("{runtime} {}", ruling.name);
            let paths = fixture_paths(runtime);
            let derive_on = |arguments: &Value| {
                let derived = browser_step(&paths, &ruling.tool, arguments, &pages, &FX.subjects);
                assert!(derived.query.is_none(), "{name}");
                let turn = TurnContext {
                    runtime,
                    ..FX.turn.clone()
                };
                Operation::new(name.as_str(), turn, derived.facts, arguments.clone()).unwrap()
            };
            let op = derive_on(&ruling.arguments);
            let assessment = assess(&op);
            let ruled = decide_check(&op, &Joined::table(&assessment), &Coverage::none(&op), &[]);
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
                    operation: (check.kind == crate::engine::policy::table::Kind::Action)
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
                Operation::new(name.as_str(), op.context().clone(), derived.facts, moved).unwrap()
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

    use super::{Deserialize, LazyLock};
    use crate::engine::facts::{inside, normalize, resolve};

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
            "../../../../../config/fixtures/host/properties.json"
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

/// A tool EVY has no rule for still gives the classifier its inputs, all of them unknown facts.
#[test]
fn an_unknown_operation_has_inputs_for_the_classifier() {
    let case = (FX.cases.iter())
        .find(|case| {
            TOOL_FACTS
                .rule(case.runtime, case.request["tool"].as_str().unwrap())
                .is_none()
        })
        .expect("a case of a tool without a rule");
    let derived = derived(case);
    assert!(matches!(derived.shown, Shown::Tool), "{}", case.name);
    let inputs = crate::engine::classifier::projection::project(&derived.facts).unwrap();
    assert!(!inputs.is_empty());
    assert!(!crate::engine::classifier::verified(&inputs));
}
