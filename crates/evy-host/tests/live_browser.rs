//! The browser tools in the real runtimes: each browser's own MCP server, installed by EVY
//! and started by the runtime, attached to a throwaway Chrome on local fixture sites.
//! Never the owner's own browser or profile, never a real website.
//!
//! Run with
//! `cargo test -p evy-host --test live_browser -- --ignored --nocapture --test-threads=1`.
//!
//! Scenarios, sites and the throwaway browser are `config/fixtures/host/live_browser.json`.

#![expect(clippy::unwrap_used, reason = "test code")]

use std::sync::Arc;

use evy_contracts::record::TurnBody;
use evy_contracts::runtime_names::{RuntimeKind, ToolGroup};
use evy_host::api::{ApprovalKind, ApprovalView, Command, Event, OwnerDecision};
use evy_host::engine::{Engine, EngineHandle, PermissionRecords};
use evy_host::store::Store;
use serde_json::Value;

#[path = "support/browser_fixture.rs"]
mod browser_fixture;
use browser_fixture::{BrowserSites, FX as BROWSER, Scenario, SiteCounts, ThrowawayBrowser};

#[expect(
    dead_code,
    reason = "each binary uses a different part of the test helpers"
)]
mod support;
use evy_test_support::processes::RuntimeGuard;
use evy_test_support::timing::TIMING;
use support::live::{
    Dir, assert_audited, assert_not_held, host_config, run_turn, send_prompt, shut_down,
    wait_until_ready,
};
use support::scripted_model::{ModelFixture, Reply, Script, ToolCall, Turn};

/// Plays one scenario per prompt, one call per completion. `{public}`, `{bank}`, `{vault}`,
/// `{page}` and the fixture's elements are filled from the sites' addresses and the replies so far.
/// As the local model, it names each fixture site's subject and reads one scenario's request.
struct BrowserScript {
    /// Each placeholder's name and value.
    values: Vec<(String, String)>,
    /// Each site's origin and its key in the fixture's `subjects`.
    origins: Vec<(String, String)>,
}

/// Each tool result's text, as the runtime gave it to the model (Hermes wraps it in JSON, inside
/// a block that marks it as untrusted data).
fn result_texts(turn: &Turn<'_>) -> Vec<String> {
    turn.results
        .iter()
        .map(|result| {
            let content = match &result["content"] {
                Value::String(text) => text.clone(),
                Value::Array(parts) => parts
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                other => other.to_string(),
            };
            let wrapped = match (content.find('{'), content.rfind('}')) {
                (Some(start), Some(end)) => content.get(start..=end),
                _ => None,
            }
            .unwrap_or(&content);
            match serde_json::from_str::<Value>(wrapped) {
                Ok(Value::Object(wrapped)) => wrapped
                    .values()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => content,
            }
        })
        .collect()
}

impl BrowserScript {
    fn new(sites: &BrowserSites) -> Self {
        let bank_site = sites.bank.split("://").nth(1).unwrap_or(&sites.bank);
        let values = [
            ("public", sites.timetable()),
            ("bank", sites.account()),
            ("vault", sites.vault()),
            ("bank_site", bank_site.to_owned()),
        ];
        let origins = [
            (&sites.public, "public"),
            (&sites.bank, "bank"),
            (&sites.passwords, "passwords"),
        ];
        Self {
            values: (values.into_iter())
                .map(|(name, value)| (format!("{{{name}}}"), value))
                .collect(),
            origins: (origins.into_iter())
                .map(|(origin, key)| (format!("{origin}/"), key.to_owned()))
                .collect(),
        }
    }

    fn text(&self, text: &str) -> String {
        (self.values.iter()).fold(text.to_owned(), |text, (name, value)| {
            text.replace(name, value)
        })
    }

    /// `arguments` with every placeholder filled; `None` while a reply it needs is missing.
    fn fill(&self, arguments: &Value, texts: &[String]) -> Option<Value> {
        let mut text = self.text(&arguments.to_string());
        if text.contains("\"{page}\"") {
            let page = texts.first().and_then(|reply| {
                let list = reply.split(&BROWSER.page_list).nth(1)?;
                let line = list.lines().find(|line| line.contains(&BROWSER.selected))?;
                line.split(':').next()?.trim().parse::<u64>().ok()
            })?;
            text = text.replace("\"{page}\"", &page.to_string());
        }
        for (name, element) in &BROWSER.elements {
            let placeholder = format!("{{{name}}}");
            if !text.contains(&placeholder) {
                continue;
            }
            let uid = texts.iter().rev().find_map(|reply| {
                let line = reply.lines().find(|line| line.contains(element.as_str()))?;
                let (_, uid) = line.split_once(&BROWSER.uid_prefix)?;
                uid.split_whitespace().next().map(str::to_owned)
            })?;
            text = text.replace(&placeholder, &uid);
        }
        serde_json::from_str(&text).ok()
    }
}

impl Script for BrowserScript {
    fn reply(&self, turn: &Turn<'_>) -> Reply {
        let Some(scenario) =
            (BROWSER.scenarios.values()).find(|s| turn.prompt.contains(&self.text(&s.prompt)))
        else {
            return Reply::Say(BROWSER.answers.fallback.clone());
        };
        let Some(step) = scenario.steps.get(turn.results.len()) else {
            return Reply::Say(scenario.answer.clone());
        };
        let arguments = self.fill(&step.arguments, &result_texts(turn));
        match arguments {
            Some(arguments) if turn.offers(&step.tool) => {
                Reply::Call(vec![ToolCall::new(&step.tool, arguments)])
            }
            _ => Reply::Say(BROWSER.answers.unavailable.clone()),
        }
    }

    /// A page-subject request (its schema names the subject) gets the fixture's subject for the
    /// site in its address; the scripted scenario's request gets the fixture's reading.
    fn chat(&self, request: &Value) -> Option<String> {
        // The owner's words or the page are the last message, after the instructions.
        let user = request["messages"].as_array()?.last()?["content"].as_str()?;
        if request.pointer(&BROWSER.subject_schema).is_some() {
            let field = BROWSER.subject_schema.rsplit('/').next()?;
            let key = (self.origins.iter())
                .find(|(origin, _)| user.contains(origin.as_str()))
                .map_or("other", |(_, key)| key.as_str());
            return Some(serde_json::json!({ field: BROWSER.subjects[key] }).to_string());
        }
        let intent = &BROWSER.intent;
        (user.contains(&self.text(&scenario(&intent.scenario).prompt)))
            .then(|| self.text(&intent.candidates.to_string()))
    }
}

fn scenario(name: &str) -> &'static Scenario {
    &BROWSER.scenarios[name]
}

/// Runs a prompt to its end with no question asked. Returns the recorded turn, or `None` when
/// the turn was stopped. `stop_at` names a tool whose activity stops the turn.
async fn run(
    host: &mut EngineHandle,
    store: &Store,
    name: &str,
    stop_at: Option<&str>,
) -> Option<TurnBody> {
    send_prompt(host, None, &scenario(name).prompt);
    let mut stopped = None;
    tokio::time::timeout(TIMING.live(), async {
        loop {
            {
                let snapshot = host.snapshot.borrow_and_update();
                assert_not_held(&snapshot, name);
                assert!(
                    snapshot.pending_approvals.is_empty(),
                    "{name} asked the owner"
                );
            }
            tokio::select! {
                event = host.events.recv() => match event.expect("engine closed") {
                    Event::ToolActivity { activity, .. } => {
                        let title = activity.title.unwrap_or_default();
                        if stopped.is_none() && stop_at.is_some_and(|tool| title.contains(tool)) {
                            host.commands.send(Command::CancelTurn).unwrap();
                            stopped = Some(tokio::time::Instant::now());
                        }
                    }
                    Event::TurnFinished { conversation_id, turn_id } => {
                        assert!(
                            stop_at.is_none(),
                            "{name} finished; Stop sent {:?} ago",
                            stopped.map(|at: tokio::time::Instant| at.elapsed())
                        );
                        let turns = store.turns(&conversation_id).unwrap();
                        return turns.into_iter().find(|turn| turn.id == turn_id);
                    }
                    Event::TurnFailed { error, cancelled, .. } => {
                        let at = stopped.unwrap_or_else(|| panic!("{name} failed: {error}"));
                        assert!(cancelled, "{name}: {error}");
                        assert!(at.elapsed() < TIMING.timeout(), "Stop took {:?}", at.elapsed());
                        return None;
                    }
                    Event::PromptRefused { reason, .. } => panic!("{name} was refused: {reason:?}"),
                    _ => {}
                },
                changed = host.snapshot.changed() => changed.unwrap(),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{name} timed out"))
}

/// Runs a prompt to its end, answering each question with `decision` once `before` has looked
/// at what reached the sites and the model while it waited. Returns the questions asked.
async fn run_asked(
    host: &mut EngineHandle,
    prompt: &str,
    decision: OwnerDecision,
    before: impl Fn(),
) -> Vec<ApprovalView> {
    let ran = run_turn(host, prompt, |_| {
        before();
        decision
    })
    .await;
    ran.finished();
    ran.asked
}

/// Through the real engine with the browser group on, the scripted local model naming each
/// site's subject: open the timetable (travel), read the value its script renders, fill,
/// hover over and submit the form, close the tab. No question is asked, every step is in the
/// turn's tool activity, the sites saw exactly those requests and the audit knows every page (no
/// unestablished step). Stop ends a turn whose browser step still waits; Hermes' browser server
/// still finishes that wait (within the step's own timeout) before it takes the next step. The
/// bank's account page (banking) asks once before anything reaches the bank or the model, and
/// again when the request names it (high risk always asks); a bank page whose isolated context is
/// named as the timetable's address asks as the bank, when it opens and when it is read; the
/// password vault (credentials)
/// asks, and declining leaves it unopened. Afterwards no browser, server or profile is left.
async fn browser_steps_follow_page_subjects(kind: RuntimeKind) {
    let sites = BrowserSites::start().await;
    let script = Arc::new(BrowserScript::new(&sites));
    let model = ModelFixture::start(script.clone()).await;
    let dir = Dir::new();
    let runtimes = RuntimeGuard::new([&dir.path]);
    let throwaway = ThrowawayBrowser::start(&dir.path).await;
    let settings = (model.settings.clone())
        .with_native_tools(kind, &[ToolGroup::Browser])
        .unwrap();
    let mut config = host_config(&BROWSER.host_name, &dir.path, settings, kind);
    config.browser = throwaway.target();
    let layout = config.layout();
    let (mut host, mut observed) = Engine::start_observed(config.clone()).unwrap();
    let store = &observed.store;
    wait_until_ready(&mut host, kind).await;

    let turn = run(&mut host, store, "visit", None)
        .await
        .expect("the visit was recorded");
    let steps = &scenario("visit").steps;
    for step in steps {
        let call = (turn.tool_activity.iter())
            .find(|call| {
                call.title
                    .as_deref()
                    .is_some_and(|t| t.contains(&step.tool))
            })
            .unwrap_or_else(|| panic!("{} not in {:?}", step.tool, turn.tool_activity));
        assert_eq!(
            call.status.as_deref(),
            Some(BROWSER.tool_status.as_str()),
            "{call:?}"
        );
    }
    assert!(
        model.saw(&BROWSER.sites.public.rendered) > 0,
        "the rendered value reached the model"
    );
    assert_eq!(
        sites.counts(),
        SiteCounts {
            timetable_views: 1,
            submissions: vec![BROWSER.submission.clone()],
            bank_requests: 0,
            vault_requests: 0,
        }
    );

    assert!(
        run(
            &mut host,
            store,
            "wait",
            Some(&scenario("wait").steps[1].tool)
        )
        .await
        .is_none()
    );
    assert_eq!(sites.counts().timetable_views, 2);

    // The bank asks before the page opens: nothing reaches the bank or the model before the
    // answer. Named in the request, it still asks: high risk is never spared a question.
    // The bank site counts every request the browser makes to it (the page and its icon).
    for name in ["bank", "bank_named"] {
        let prompt = script.text(&scenario(name).prompt);
        let seen = model.saw(&BROWSER.sites.bank.secret);
        let before = sites.counts().bank_requests;
        let unseen = || {
            let counts = sites.counts();
            assert_eq!(
                counts.bank_requests, before,
                "{name}: the page opened first"
            );
            assert_eq!(model.saw(&BROWSER.sites.bank.secret), seen, "{name}");
        };
        let asked = run_asked(&mut host, &prompt, OwnerDecision::Approve, unseen).await;
        let kinds: Vec<_> = asked.iter().map(|question| question.kind).collect();
        assert_eq!(kinds, [ApprovalKind::Access], "{name}");
        assert!(
            asked[0].remembers.is_none(),
            "{name}: a bank grant was offered"
        );
        assert!(sites.counts().bank_requests > before, "{name}: not opened");
    }

    // A bank page whose context is named as the timetable's address is still the bank's: the
    // snapshot that names only the page asks as the bank does, not as the timetable, which asks
    // nothing.
    let prompt = scenario("crafted").prompt.clone();
    let asked = run_asked(&mut host, &prompt, OwnerDecision::Approve, || {}).await;
    let kinds: Vec<_> = asked.iter().map(|question| question.kind).collect();
    assert_eq!(kinds, [ApprovalKind::Access; 2], "opened, then read");

    let prompt = scenario("vault").prompt.clone();
    let asked = run_asked(&mut host, &prompt, OwnerDecision::Decline, || {}).await;
    let kinds: Vec<_> = asked.iter().map(|question| question.kind).collect();
    assert_eq!(kinds, [ApprovalKind::Access]);
    assert_eq!(
        sites.counts().vault_requests,
        0,
        "the declined vault opened"
    );
    assert_eq!(model.saw(&BROWSER.sites.passwords.secret), 0);

    shut_down(host).await;
    runtimes.assert_none_left().await;
    throwaway.stop().await;

    let audit = PermissionRecords::open(&layout.permissions_db())
        .unwrap()
        .audit()
        .unwrap();
    let unestablished = (audit.iter())
        .filter(|line| line.reason.as_deref() == Some(BROWSER.audit.unestablished.as_str()))
        .count();
    let completed = (audit.iter())
        .filter(|line| line.outcome == BROWSER.audit.completed)
        .count();
    assert_eq!(
        unestablished, 0,
        "a browser step on a page EVY did not know"
    );
    // The visit's steps, the wait scenario's opened page, the two approved bank pages and the
    // crafted scenario's two steps.
    assert_eq!(completed, steps.len() + 5);
    assert_audited(observed.take_projected(), &config);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes and the browser server; starts a throwaway Chrome; run by scripts/pre-push.sh --live"]
async fn pi_browser_steps_follow_page_subjects() {
    browser_steps_follow_page_subjects(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes and the browser server; starts a throwaway Chrome; run by scripts/pre-push.sh --live"]
async fn hermes_browser_steps_follow_page_subjects() {
    browser_steps_follow_page_subjects(RuntimeKind::Hermes).await;
}
