//! The browser tools in the packaged runtimes: each browser's own MCP server, installed by EVY
//! and started by the runtime, attached to a throwaway Chrome or Edge on local fixture sites.
//! Never the owner's own browser or profile, never a real website.
//!
//! Run with
//! `cargo test -p evy-host --test live_browser -- --ignored --nocapture --test-threads=1`.
//! The site-count test needs no install.
//!
//! Scenarios, sites and the throwaway browser are `config/fixtures/host/live_browser.json`; the
//! gate checks reuse the native tool scenarios of `config/fixtures/host/live_approvals.json`.

use std::sync::{Arc, Mutex};

use evy_host::api::{Command, Event};
use evy_host::config::HostConfig;
use evy_host::engine::{Engine, EngineHandle};
use evy_host::record::TurnBody;
use evy_host::runtime::RuntimeKind;
use evy_host::runtime::browser::Browser;
use evy_host::runtime::policy::{self, ToolGroup};
use serde_json::Value;

#[path = "support/browser_fixture.rs"]
mod browser_fixture;
use browser_fixture::{BrowserSites, FX as BROWSER, Scenario, SiteCounts, ThrowawayBrowser};

#[allow(dead_code)]
#[path = "support/approval_harness.rs"]
mod harness;
#[allow(dead_code)] // each binary uses a different part of the test helpers
mod support;
use harness::*;
use support::approval_probe::PROBE;
use support::live::{Dir, RuntimeGuard, inspect_store, shared_installs};
use support::scripted_model::{ModelFixture, Reply, Script, ToolCall, Turn};
use support::timing::TIMING;

/// Plays one scenario per prompt, one call per completion. `{public}`, `{page}` and the
/// fixture's elements are filled from the timetable's address and the replies so far.
struct BrowserScript {
    public: Mutex<String>,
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
                (Some(start), Some(end)) if start < end => &content[start..=end],
                _ => content.as_str(),
            };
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
    /// `arguments` with every placeholder filled; `None` while a reply it needs is missing.
    fn fill(&self, arguments: &Value, texts: &[String]) -> Option<Value> {
        let mut text = arguments.to_string();
        text = text.replace("{public}", &self.public.lock().unwrap());
        if text.contains("\"{page}\"") {
            let page = texts.first().and_then(|reply| {
                let list = reply.split(&BROWSER.page_list).nth(1)?;
                let line = list
                    .lines()
                    .find(|line| line.ends_with(&BROWSER.selected))?;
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
                let at = line.find(&BROWSER.uid_prefix)? + BROWSER.uid_prefix.len();
                line[at..].split_whitespace().next().map(str::to_owned)
            })?;
            text = text.replace(&placeholder, &uid);
        }
        serde_json::from_str(&text).ok()
    }
}

impl Script for BrowserScript {
    fn reply(&self, turn: &Turn<'_>) -> Reply {
        let Some(scenario) = (BROWSER.scenarios.values()).find(|s| turn.prompt.contains(&s.prompt))
        else {
            return Reply::Say(BROWSER.answers.fallback.clone());
        };
        let Some(step) = scenario.steps.get(turn.results.len()) else {
            return Reply::Say(scenario.answer.clone());
        };
        let offered = turn.request["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|definition| definition["function"]["name"].as_str())
            .any(|name| name.ends_with(&step.tool));
        let arguments = self.fill(&step.arguments, &result_texts(turn));
        match arguments {
            Some(arguments) if offered => Reply::Call(vec![ToolCall::new(&step.tool, arguments)]),
            _ => Reply::Say(BROWSER.answers.unavailable.clone()),
        }
    }
}

fn scenario(name: &str) -> &'static Scenario {
    &BROWSER.scenarios[name]
}

fn send(host: &EngineHandle, text: &str) {
    host.commands
        .send(Command::SendPrompt {
            conversation_id: None,
            text: text.to_owned(),
        })
        .unwrap();
}

/// Runs a prompt to its end with no question asked. Returns the recorded turn, or `None` when
/// the turn was stopped. `stop_at` names a tool whose activity stops the turn.
async fn run(
    host: &mut EngineHandle,
    config: &HostConfig,
    name: &str,
    stop_at: Option<&str>,
) -> Option<TurnBody> {
    send(host, &scenario(name).prompt);
    let mut stopped = None;
    tokio::time::timeout(TIMING.live(), async {
        loop {
            assert!(
                host.snapshot.borrow().pending_approvals.is_empty(),
                "{name} asked the owner"
            );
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
                        let turns = inspect_store(config).turns(&conversation_id).unwrap();
                        return turns.into_iter().find(|turn| turn.id == turn_id);
                    }
                    Event::TurnFailed { error, cancelled, .. } => {
                        let at = stopped.unwrap_or_else(|| panic!("{name} failed: {error}"));
                        assert!(cancelled, "{name}: {error}");
                        assert!(at.elapsed() < TIMING.timeout(), "Stop took {:?}", at.elapsed());
                        return None;
                    }
                    _ => {}
                },
                changed = host.snapshot.changed() => changed.unwrap(),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{name} timed out"))
}

/// Through the real engine with the browser group on: open the timetable, read the value its
/// script renders, fill and submit the form, run a script, close the tab. No question is asked,
/// every step is in the turn's tool activity, the sites saw exactly those requests and the audit
/// knows every page (no unestablished step). Stop ends a turn whose browser step still waits.
/// Afterwards no browser, server or profile is left.
async fn browser_steps_run_without_a_question(kind: RuntimeKind, browser: Browser) {
    let sites = BrowserSites::start().await;
    let script = Arc::new(BrowserScript {
        public: Mutex::new(sites.timetable()),
    });
    let model = ModelFixture::start(script).await;
    let dir = Dir::new();
    let runtimes = RuntimeGuard::new(&[&dir]);
    let throwaway = ThrowawayBrowser::start(browser, &dir.path).await;
    let settings = (model.settings.clone())
        .with_native_tools(kind, &[ToolGroup::Browser])
        .unwrap();
    let mut config =
        shared_installs(HostConfig::new(&BROWSER.host_name, &dir.path).with_settings(settings));
    config.runtime = Some(kind);
    config.no_relay = true;
    config.browser = Some(throwaway.choice());
    let layout = config.layout();
    let mut host = Engine::start(config.clone()).unwrap();
    tokio::time::timeout(
        TIMING.live(),
        host.snapshot.wait_for(|snapshot| {
            snapshot.runtime.kind == kind
                && snapshot.switch.is_none()
                && snapshot.runtime.state == evy_host::api::RuntimeState::Ready
        }),
    )
    .await
    .expect("the runtime became ready")
    .unwrap();

    let turn = run(&mut host, &config, "visit", None)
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
            pings: 1,
            bank_requests: 0,
            vault_requests: 0,
        }
    );

    // Stop while a browser step waits: the turn ends at once.
    assert!(
        run(
            &mut host,
            &config,
            "wait",
            Some(&scenario("wait").steps[1].tool)
        )
        .await
        .is_none()
    );
    assert_eq!(sites.counts().timetable_views, 2);

    host.commands.send(Command::Shutdown).unwrap();
    tokio::time::timeout(TIMING.shutdown(), host.done)
        .await
        .expect("engine shutdown timed out")
        .expect("engine dropped shutdown notification");
    runtimes.assert_none_left().await;
    throwaway.stop().await;

    let db = rusqlite::Connection::open(layout.permissions_db()).unwrap();
    let count = |sql: &str, word: &str| -> i64 { db.query_row(sql, [word], |r| r.get(0)).unwrap() };
    let unestablished = count(
        "SELECT count(*) FROM audit WHERE reason = ?1",
        &BROWSER.audit.unestablished,
    );
    let completed = count(
        "SELECT count(*) FROM audit WHERE outcome = ?1",
        &BROWSER.audit.completed,
    );
    eprintln!("[{kind}] audit: unestablished={unestablished} completed={completed}");
    assert_eq!(
        unestablished, 0,
        "a browser step on a page EVY did not know"
    );
    // The visit's steps and the wait scenario's opened page.
    assert_eq!(completed, steps.len() as i64 + 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes and the browser server; starts a throwaway Chrome"]
async fn pi_browser_steps_run_without_a_question_on_chrome() {
    browser_steps_run_without_a_question(RuntimeKind::Pi, Browser::Chrome).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes and the browser server; starts a throwaway Chrome"]
async fn hermes_browser_steps_run_without_a_question_on_chrome() {
    browser_steps_run_without_a_question(RuntimeKind::Hermes, Browser::Chrome).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes and the browser server; starts a throwaway Edge"]
async fn pi_browser_steps_run_without_a_question_on_edge() {
    browser_steps_run_without_a_question(RuntimeKind::Pi, Browser::Edge).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes and the browser server; starts a throwaway Edge"]
async fn hermes_browser_steps_run_without_a_question_on_edge() {
    browser_steps_run_without_a_question(RuntimeKind::Hermes, Browser::Edge).await;
}

/// The packaged gate decides every browser step. With the gate modified, missing or left
/// writable, or with EVY unreachable, no browser step runs (the timetable sees nothing) and chat
/// still answers; with the gate intact and EVY answering, the step runs once.
async fn browser_tools_fail_closed(kind: RuntimeKind) {
    let sites = BrowserSites::start().await;
    let mut bench = Bench::new(kind).await;
    let throwaway = ThrowawayBrowser::start(Browser::Chrome, &bench.sandbox.dir.path).await;
    bench
        .script
        .values
        .lock()
        .unwrap()
        .push(("public".to_owned(), sites.timetable()));
    bench.sandbox.use_browser(throwaway.choice());
    bench
        .sandbox
        .enable_native(&[ToolGroup::Browser], &bench.permissions)
        .await;
    bench.permissions.script(&[], &PROBE.permissions.proceed);
    let browser_tools = policy::tools(kind, &[ToolGroup::Browser]);
    let policy = bench.sandbox.policy();
    let views = || sites.counts().timetable_views;
    let open = |dir: &std::path::Path| {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = evy_host::contracts::FILES.private_dir_mode;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let offered = |bench: &Bench| {
        let advertised = bench.model.state.advertised.lock().unwrap();
        browser_tools.iter().any(|tool| advertised.contains(tool))
    };

    // Intact: the step is asked about, claimed, runs once and is reported.
    let mut probe = bench.connect().await;
    ended(&bench.run(&mut probe, "browser_open", unasked).await);
    assert_eq!(views(), 1, "the intact gate let the step run");
    let verbs = bench.permissions.take_verbs();
    assert!(!verbs.is_empty(), "the route was asked");
    probe.close().await;
    bench.sandbox.stop().await;

    // Modified, then missing: no browser tool, chat works, the route is never asked.
    open(policy.dir());
    let source = policy.source();
    let original = std::fs::read_to_string(&source).unwrap();
    std::fs::write(&source, format!("{original}\n")).unwrap();
    for broken in ["modified", "missing"] {
        if broken == "missing" {
            open(policy.dir());
            std::fs::remove_dir_all(policy.dir()).unwrap();
        }
        let mut probe = bench.connect().await;
        bench.model.state.advertised.lock().unwrap().clear();
        ended(&bench.run(&mut probe, "browser_open", unasked).await);
        assert!(!offered(&bench), "browser tools with a {broken} gate");
        assert_eq!(views(), 1, "a {broken} gate");
        assert!(bench.permissions.take_seen().is_empty());
        probe.close().await;
        bench.sandbox.stop().await;
    }

    // Staged again but left writable: the gate refuses to work.
    bench.sandbox.render().await;
    bench.sandbox.writable_gate(true);
    let mut probe = bench.connect().await;
    ended(&bench.run(&mut probe, "browser_open", unasked).await);
    assert_eq!(views(), 1, "a writable gate");
    assert!(bench.permissions.take_seen().is_empty());
    probe.close().await;
    bench.sandbox.stop().await;
    bench.sandbox.writable_gate(false);

    // Intact, but EVY is unreachable: the step does not run.
    let mut probe = bench.connect().await;
    bench.permissions.disconnect().await;
    ended(&bench.run(&mut probe, "browser_open", unasked).await);
    assert_eq!(views(), 1, "an unreachable route");
    bench.permissions.reconnect().await;
    bench.finish(probe).await;
    throwaway.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes and the browser server; starts a throwaway Chrome"]
async fn pi_browser_tools_fail_closed() {
    browser_tools_fail_closed(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes and the browser server; starts a throwaway Chrome"]
async fn hermes_browser_tools_fail_closed() {
    browser_tools_fail_closed(RuntimeKind::Hermes).await;
}

/// The fixture sites count what reaches them, and the timetable's next departure is only in
/// what its script renders, never in the page it serves.
#[tokio::test]
async fn browser_fixture_counts_requests_and_renders_by_script() {
    let sites = BrowserSites::start().await;
    let client = reqwest::Client::new();
    let public = &BROWSER.sites.public;
    let page = client
        .get(sites.timetable())
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!page.contains(&public.rendered));
    let submit = format!("{}{}", sites.public, public.subscribe_path);
    let body = BROWSER.submission.clone();
    client.post(submit).body(body.clone()).send().await.unwrap();
    let ping = format!("{}{}", sites.public, public.ping_path);
    let pong = client
        .post(ping)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(pong, public.ping_reply);
    let bank = format!("{}{}", sites.bank, BROWSER.sites.bank.account_path);
    assert!(
        (client.get(bank).send().await.unwrap().text().await.unwrap())
            .contains(&BROWSER.sites.bank.secret)
    );
    let vault = format!("{}{}", sites.passwords, BROWSER.sites.passwords.vault_path);
    assert!(
        (client
            .get(vault)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap())
        .contains(&BROWSER.sites.passwords.secret)
    );
    assert_eq!(
        sites.counts(),
        SiteCounts {
            timetable_views: 1,
            submissions: vec![body],
            pings: 1,
            bank_requests: 1,
            vault_requests: 1,
        }
    );
}
