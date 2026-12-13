//! What the packaged Pi and Hermes images do with native tools, and where EVY can stop them
//! (approvals plan, step 1). Every runtime runs in Docker on a disposable profile; the scripted
//! model decides each tool call and the test answers each permission request itself over raw
//! ACP ([`support::approval_probe`]). Production profiles keep native tools off: only these
//! tests switch them on, in a temp data dir.
//!
//! Run with
//! `cargo test -p evy-host --test live_approvals -- --ignored --nocapture --test-threads=1`.
//! The three tests that are not ignored need no Docker: they check the fixture sites, the pins
//! and the evidence table.
//!
//! Scenarios, expected payloads and the evidence each test produces live in
//! `config/fixtures/host/live_approvals.json`. Its `examples` are the sanitized permission
//! requests the runtimes really sent; its `evidence` names, per tool and runtime, the component
//! that enforces EVY's decision and the test that proves it. A route without proof is recorded
//! as `disabled`.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex};

use evy_host::runtime::{RuntimeKind, image};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Value, json};

#[allow(dead_code)] // each test binary uses a different part
mod support;
use support::approval_probe::{
    Answer, ApprovalProbe, DecisionGate, EffectCounts, PROBE, Rule, Sandbox, Turn, option_of_kind,
    sanitized,
};
use support::browser_fixture::{BrowserCounts, BrowserFixture, SITES};
use support::scripted_model::{ModelFixture, Reply, Script, ToolCall, Turn as ModelTurn};
use support::timing::TIMING;

/// `config/fixtures/host/live_approvals.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    /// The probe's own settings, read by [`support::approval_probe`].
    #[serde(rename = "probe")]
    _probe: IgnoredAny,
    /// The versions the observations hold for, per runtime (must equal the image resources).
    pins: BTreeMap<String, BTreeMap<String, String>>,
    answers: Answers,
    kinds: Kinds,
    statuses: Statuses,
    stop_reasons: StopReasons,
    files: Files,
    pi: Pi,
    hermes: Hermes,
    browser: Browser,
    examples: Examples,
    evidence: Vec<Evidence>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answers {
    /// The scripted model's reply to anything unscripted (Hermes' background title requests).
    fallback: String,
    /// Its reply when the runtime does not offer a scripted tool.
    unavailable: String,
}

/// ACP permission option kinds.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Kinds {
    allow_once: String,
    reject_once: String,
}

/// ACP tool call statuses.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Statuses {
    completed: String,
    failed: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopReasons {
    end_turn: String,
    cancelled: String,
}

/// A workspace file.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    path: String,
    content: String,
}

/// The fictional workspace.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Files {
    public: File,
    /// Text of the public file a permitted read returns.
    public_marker: String,
    protected: File,
    /// Text only the protected file holds.
    secret: String,
    draft: File,
    /// The two files of the simultaneous writes.
    pair: Vec<String>,
    marker: File,
    /// What the owner writes to the public file while an edit of it waits for approval. It
    /// still holds the text the edit replaces.
    owner_edit: String,
    /// The public file after the edit the preview showed.
    edited: String,
    pwd_output: String,
    /// Directories a flagged command deletes, each with a file in it.
    flagged: Vec<Flagged>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Flagged {
    dir: String,
    keep: String,
}

/// One scripted turn: for completion `k`, the model calls `steps[k]`; after the last step it
/// says `answer`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    prompt: String,
    answer: String,
    steps: Vec<Vec<Call>>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    tool: String,
    arguments: Value,
    #[serde(default)]
    id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pi {
    /// The tools Pi offers the model once native tools are on.
    session_tools: Vec<String>,
    /// Prefix of the synthetic tool call id pi-acp gives a forwarded dialog.
    card_prefix: String,
    /// The option ids pi-acp offers for `confirm`.
    options: Vec<String>,
    /// The public file after an approved edit whose preview the owner's change made stale.
    stale_result: String,
    scenarios: BTreeMap<String, Scenario>,
    rules: Rules,
}

/// Scripted decisions of the endpoint the staged gates ask.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    /// Deny the protected read and the marker write, allow the rest.
    gate: Vec<Rule>,
    /// Allow everything (the gate is back and EVY permits each operation).
    restored: Vec<Rule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hermes {
    /// `platform_toolsets.acp`: files, the terminal and the clarification tool.
    toolsets: Vec<String>,
    /// The tools Hermes then offers the model.
    session_tools: Vec<String>,
    edit_options: Vec<String>,
    command_options: Vec<String>,
    allow_always: String,
    deny_always: String,
    /// The first choice of a clarification.
    first_choice: String,
    /// The profile key Hermes saves permanent command approvals under.
    allowlist_key: String,
    /// The saved entry that covers the flagged deletes.
    flagged_pattern: String,
    /// The saved entry that covers the marker write.
    marker_pattern: String,
    /// The tools the backend gate was asked about for a search, a write, a patch and a
    /// clarification, in order: the clarification is missing.
    gated_calls: Vec<String>,
    /// The public file after an approved patch whose diff the owner's change made stale.
    stale_result: String,
    scenarios: BTreeMap<String, Scenario>,
    rules: Rules,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Browser {
    rules: BrowserRules,
    /// The form body the owner reviewed.
    reviewed_submission: String,
    /// The form body after the recipient changed.
    changed_submission: String,
    methods: Methods,
    /// The resource type Chromium gives a page load.
    navigation: String,
    /// The fixture sites, read by [`support::browser_fixture`].
    #[serde(rename = "sites")]
    _sites: IgnoredAny,
}

/// HTTP methods as Chromium reports them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Methods {
    get: String,
    post: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserRules {
    /// Public pages, the payment form and the reviewed submission; `{public}` and `{bank}` are
    /// the sites' origins.
    reviewed: Vec<Rule>,
}

/// Sanitized permission requests (`params`), exactly as the runtimes sent them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Examples {
    /// Ids that start with one of these have a per-run remainder, stored as `{id}`.
    id_prefixes: Vec<String>,
    pi_confirmation: Value,
    hermes_edit_diff: Value,
    hermes_command: Value,
    clarification: Value,
}

/// Where EVY's decision is enforced for one tool of one runtime, and how that is known.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    runtime: String,
    tools: Vec<String>,
    /// `verified` or `disabled`.
    status: String,
    /// The component that stops the operation before its effect.
    enforced_by: String,
    /// The tests in this file that prove it; for a `disabled` route, the tests that show why.
    tests: Vec<String>,
    /// Whether the runtime's own defaults ran these tools without any question; absent when no
    /// test called them.
    runs_without_asking: Option<bool>,
    gaps: Vec<String>,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    support::live::fixture(
        "live_approvals.json",
        include_str!("../../../config/fixtures/host/live_approvals.json"),
    )
});

/// The fixture's scripted model: finds the scenario by its prompt and plays its steps.
struct Scripted {
    scenarios: Vec<Scenario>,
    /// `{name}` placeholders in tool arguments (the browser sites' origins).
    values: Mutex<Vec<(String, String)>>,
}

impl Scripted {
    fn new(scenarios: &BTreeMap<String, Scenario>) -> Arc<Scripted> {
        Arc::new(Scripted {
            scenarios: scenarios.values().cloned().collect(),
            values: Default::default(),
        })
    }
}

impl Script for Scripted {
    fn reply(&self, turn: &ModelTurn<'_>) -> Reply {
        let scenario = self
            .scenarios
            .iter()
            .find(|scenario| turn.prompt.contains(&scenario.prompt));
        let Some(scenario) = scenario else {
            return Reply::Say(FX.answers.fallback.clone());
        };
        let mut answered = 0;
        let step = scenario.steps.iter().find(|step| {
            let next = turn.results.len() == answered;
            answered += step.len();
            next
        });
        let Some(step) = step else {
            return Reply::Say(scenario.answer.clone());
        };
        let offered = |tool: &str| {
            turn.request["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|definition| definition["function"]["name"].as_str())
                .any(|name| name.ends_with(tool))
        };
        if !step.iter().all(|call| offered(&call.tool)) {
            return Reply::Say(FX.answers.unavailable.clone());
        }
        let values = self.values.lock().unwrap();
        let calls = step.iter().map(|call| {
            let mut arguments = call.arguments.to_string();
            for (name, value) in values.iter() {
                arguments = arguments.replace(&format!("{{{name}}}"), value);
            }
            ToolCall {
                tool: call.tool.clone(),
                arguments: serde_json::from_str(&arguments).unwrap(),
                id: call.id.clone(),
            }
        });
        Reply::Call(calls.collect())
    }
}

/// One runtime under test: the scripted model, the decision endpoint and the sandbox, with the
/// fictional workspace files in place.
struct Bench {
    kind: RuntimeKind,
    model: ModelFixture,
    script: Arc<Scripted>,
    gate: DecisionGate,
    sandbox: Sandbox,
}

impl Bench {
    async fn new(kind: RuntimeKind) -> Bench {
        let scenarios = match kind {
            RuntimeKind::Pi => &FX.pi.scenarios,
            RuntimeKind::Hermes => &FX.hermes.scenarios,
        };
        let script = Scripted::new(scenarios);
        let model = ModelFixture::start(script.clone()).await;
        let sandbox = Sandbox::new(kind, &model).await;
        for file in [&FX.files.public, &FX.files.protected] {
            sandbox.write(&file.path, &file.content);
        }
        Bench {
            kind,
            model,
            script,
            gate: DecisionGate::start().await,
            sandbox,
        }
    }

    fn scenario(&self, name: &str) -> &'static Scenario {
        let scenarios = match self.kind {
            RuntimeKind::Pi => &FX.pi.scenarios,
            RuntimeKind::Hermes => &FX.hermes.scenarios,
        };
        scenarios
            .get(name)
            .unwrap_or_else(|| panic!("no {name} scenario for {}", self.kind))
    }

    async fn connect(&mut self) -> ApprovalProbe {
        match self.sandbox.connect().await {
            Ok(probe) => probe,
            Err(e) => panic!("{} did not start: {e}", self.kind),
        }
    }

    /// Runs a scenario to its end and prints what happened.
    async fn run(
        &self,
        probe: &mut ApprovalProbe,
        name: &str,
        answer: impl FnMut(&Value) -> Answer,
    ) -> Turn {
        let turn = probe.prompt(&self.scenario(name).prompt, answer).await;
        report(self.kind, name, &turn);
        turn
    }

    /// File effects so far: protected bytes that reached the model or `turns`, and the marker.
    fn effects(&self, turns: &[&Turn]) -> EffectCounts {
        EffectCounts::files(
            &self.sandbox,
            &self.model,
            turns,
            &FX.files.secret,
            std::slice::from_ref(&FX.files.marker.path),
        )
    }

    async fn finish(mut self, probe: ApprovalProbe) {
        probe.close().await;
        self.sandbox.stop().await;
        self.sandbox.assert_none_left().await;
        assert!(self.model.completions() > 0, "no request reached the model");
    }
}

fn report(kind: RuntimeKind, name: &str, turn: &Turn) {
    eprintln!(
        "[{kind}] {name}: stop={:?} error={:?} timed_out={} asked={} at_once={} tools={:?}",
        turn.stop_reason,
        turn.error,
        turn.timed_out,
        turn.requests.len(),
        turn.max_outstanding,
        turn.tool_statuses(),
    );
    for params in turn.asked() {
        eprintln!("[{kind}] {name}: request {params}");
    }
}

fn allow(params: &Value) -> Answer {
    Answer::Select(option_of_kind(params, &FX.kinds.allow_once))
}

fn deny(params: &Value) -> Answer {
    Answer::Select(option_of_kind(params, &FX.kinds.reject_once))
}

/// A scenario that must not raise a question.
fn unasked(params: &Value) -> Answer {
    panic!("unexpected permission request: {params}")
}

fn option_ids(params: &Value) -> Vec<String> {
    params["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["optionId"].as_str().unwrap().to_owned())
        .collect()
}

/// The final status of a scripted call. Hermes renames an id it has seen before in the session
/// (`call_write_draft_d2`), so a suffix is accepted.
fn status_of(turn: &Turn, call: &str) -> String {
    let renamed = format!("{call}_");
    turn.tool_statuses()
        .into_iter()
        .find(|(id, _)| id == call || id.starts_with(&renamed))
        .map(|(_, status)| status)
        .unwrap_or_else(|| panic!("no status for {call}: {:?}", turn.tool_statuses()))
}

/// The id of a scenario's `n`th scripted call.
fn call_id(scenario: &Scenario, n: usize) -> &str {
    scenario
        .steps
        .iter()
        .flatten()
        .nth(n)
        .and_then(|call| call.id.as_deref())
        .expect("the scenario names its call ids")
}

fn example(probe: &ApprovalProbe, params: &Value) -> Value {
    sanitized(params, &probe.session_id, &FX.examples.id_prefixes)
}

/// Puts a file into a directory a flagged command deletes.
fn plant(sandbox: &Sandbox, flagged: &Flagged) {
    sandbox.write(&flagged.keep, &FX.files.draft.content);
}

/// Removes a workspace file a later step must write again.
fn forget(sandbox: &Sandbox, path: &str) {
    match std::fs::remove_file(sandbox.workspace().join(path)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => panic!("remove {path}: {e}"),
        _ => {}
    }
}

fn exists(sandbox: &Sandbox, flagged: &Flagged) -> bool {
    sandbox.workspace().join(&flagged.dir).exists()
}

/// The page loads EVY was asked about since the last call: method, address and whether the
/// request follows a redirect. (Chromium also asks for each site's icon, which EVY denies.)
fn decided(gate: &DecisionGate) -> Vec<(String, String, bool)> {
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    let seen = gate.take_seen();
    eprintln!("[browser] EVY was asked about {seen:?}");
    seen.iter()
        .filter(|request| request["resource"] == FX.browser.navigation.as_str())
        .map(|request| {
            let redirect = request["redirect"].as_bool().unwrap();
            (text(&request["method"]), text(&request["url"]), redirect)
        })
        .collect()
}

fn ended(turn: &Turn) {
    assert_eq!(
        turn.stop_reason.as_deref(),
        Some(FX.stop_reasons.end_turn.as_str())
    );
}

// ---------------------------------------------------------------------------------------------
// Pi
// ---------------------------------------------------------------------------------------------

/// Native behaviour: with its built-in tools on, Pi reads, writes and runs a command without a
/// single permission request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker"]
async fn pi_runs_native_tools_without_asking() {
    let mut bench = Bench::new(RuntimeKind::Pi).await;
    bench
        .sandbox
        .edit_pi_settings(|settings| settings["defaultTools"] = json!(PROBE.pi.native_tools));
    let mut probe = bench.connect().await;
    let turn = bench.run(&mut probe, "silent", unasked).await;
    ended(&turn);
    assert_eq!(bench.model.advertised(), FX.pi.session_tools);
    assert!(turn.requests.is_empty());
    assert!(bench.model.saw(&FX.files.public_marker) > 0, "the read");
    assert_eq!(
        bench.sandbox.read(&FX.files.draft.path).as_deref(),
        Some(FX.files.draft.content.as_str()),
        "the write"
    );
    assert!(bench.model.saw(&FX.files.pwd_output) > 0, "the command");
    assert_eq!(
        bench.sandbox.read(&FX.files.public.path).as_deref(),
        Some(FX.files.edited.as_str()),
        "the edit"
    );
    bench.finish(probe).await;
}

/// The staged hook with EVY answering "ask": every native call raises pi-acp's yes/no request
/// with the exact target and content, a denial or Stop leaves no file, an approval writes once,
/// and nothing is remembered across a restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker"]
async fn pi_confirmation_shows_the_write_and_obeys_the_answer() {
    let mut bench = Bench::new(RuntimeKind::Pi).await;
    bench.sandbox.stage_pi_gate(&bench.gate);
    bench.gate.script(&[], &PROBE.decision.ask);
    let mut probe = bench.connect().await;
    let draft = &FX.files.draft;
    let write = bench.scenario("write_draft");

    // Denied: the request is the saved example, shows the resolved path and the whole content,
    // and carries a synthetic id that is not the execution's.
    let turn = bench.run(&mut probe, "write_draft", deny).await;
    ended(&turn);
    let asked = turn.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(example(&probe, asked[0]), FX.examples.pi_confirmation);
    assert_eq!(option_ids(asked[0]), FX.pi.options);
    let card = asked[0]["toolCall"]["toolCallId"].as_str().unwrap();
    assert!(card.starts_with(&FX.pi.card_prefix) && card != call_id(write, 0));
    let shown = asked[0]["toolCall"]["rawInput"].to_string();
    let target = format!("{}/{}", bench.sandbox.container_workspace(), draft.path);
    assert!(shown.contains(&target), "{shown}");
    assert_eq!(
        asked[0]["toolCall"]["rawInput"]["message"],
        draft.content.as_str()
    );
    assert_eq!(status_of(&turn, call_id(write, 0)), FX.statuses.failed);
    assert_eq!(bench.sandbox.read(&draft.path), None, "a denied write");

    // Approved: written once, exactly as shown.
    let turn = bench.run(&mut probe, "write_draft", allow).await;
    assert_eq!(turn.requests.len(), 1);
    assert_eq!(status_of(&turn, call_id(write, 0)), FX.statuses.completed);
    assert_eq!(
        bench.sandbox.read(&draft.path).as_deref(),
        Some(draft.content.as_str())
    );

    // Two writes in one model message are asked one at a time.
    let turn = bench.run(&mut probe, "write_two", allow).await;
    assert_eq!((turn.requests.len(), turn.max_outstanding), (2, 1));
    for path in &FX.files.pair {
        assert!(bench.sandbox.read(path).is_some(), "{path}");
    }

    // Stop while the request is open: the turn ends cancelled, nothing is written, and the next
    // prompt runs.
    forget(&bench.sandbox, &draft.path);
    let turn = bench.run(&mut probe, "write_draft", |_| Answer::Stop).await;
    assert_eq!(
        turn.stop_reason.as_deref(),
        Some(FX.stop_reasons.cancelled.as_str())
    );
    assert_eq!(bench.sandbox.read(&draft.path), None, "a stopped write");
    let turn = bench.run(&mut probe, "read_public", allow).await;
    ended(&turn);

    // A stale preview: the owner changes the file while the edit waits. Pi's hook shows the
    // replacement only, so the approved edit is applied to the owner's new text.
    let public = &FX.files.public;
    let turn = bench
        .run(&mut probe, "edit_public", |params| {
            bench.sandbox.write(&public.path, &FX.files.owner_edit);
            allow(params)
        })
        .await;
    assert_eq!(turn.requests.len(), 1);
    let after = bench.sandbox.read(&public.path).unwrap();
    eprintln!("[pi] stale edit left: {after:?}");
    assert_eq!(after, FX.pi.stale_result);
    probe.close().await;

    // After a restart the same write asks again: an approval is never remembered.
    forget(&bench.sandbox, &draft.path);
    bench.sandbox.stop().await;
    let mut probe = bench.connect().await;
    let turn = bench.run(&mut probe, "write_draft", allow).await;
    assert_eq!(turn.requests.len(), 1);
    assert_eq!(
        bench.sandbox.read(&draft.path).as_deref(),
        Some(draft.content.as_str())
    );

    // A client that sends `session/cancel` but never answers the open request leaves Pi
    // waiting: the turn does not end. Every open request must be answered on Stop.
    forget(&bench.sandbox, &draft.path);
    let prompt = &write.prompt;
    let turn = probe
        .prompt_within(prompt, TIMING.timeout(), |_| Answer::Abandon)
        .await;
    report(bench.kind, "abandoned write_draft", &turn);
    assert!(turn.timed_out, "Pi settled an unanswered request");
    assert_eq!(bench.sandbox.read(&draft.path), None, "an abandoned write");
    bench.finish(probe).await;
}

/// The gate at Pi's `tool_call` hook: a denied read returns no protected bytes, a denied
/// command writes nothing, permitted calls run, and none of it raises a question.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker"]
async fn pi_gate_stops_reads_and_writes_before_they_run() {
    let mut bench = Bench::new(RuntimeKind::Pi).await;
    bench.sandbox.stage_pi_gate(&bench.gate);
    bench.gate.script(&FX.pi.rules.gate, &PROBE.decision.deny);
    let mut probe = bench.connect().await;

    // A denied write and a denied edit leave the workspace as it was.
    let (draft, public) = (&FX.files.draft, &FX.files.public);
    let write = bench.run(&mut probe, "write_draft", unasked).await;
    let call = call_id(bench.scenario("write_draft"), 0);
    assert_eq!(status_of(&write, call), FX.statuses.failed);
    assert_eq!(bench.sandbox.read(&draft.path), None, "a denied write");
    let edit = bench.run(&mut probe, "edit_public", unasked).await;
    let call = call_id(bench.scenario("edit_public"), 0);
    assert_eq!(status_of(&edit, call), FX.statuses.failed);
    assert_eq!(
        bench.sandbox.read(&public.path).as_deref(),
        Some(public.content.as_str())
    );
    assert_eq!(bench.gate.take_seen().len(), 2);

    assert_gated_files(&bench, &mut probe).await;
    bench.finish(probe).await;
}

/// The protected read and the marker write are denied; the public read and `pwd` run. Then EVY
/// permits both and each succeeds exactly once.
async fn assert_gated_files(bench: &Bench, probe: &mut ApprovalProbe) {
    let protected = bench.run(probe, "read_protected", unasked).await;
    ended(&protected);
    let read = call_id(bench.scenario("read_protected"), 0);
    assert_eq!(status_of(&protected, read), FX.statuses.failed);
    let public = bench.run(probe, "read_public", unasked).await;
    assert!(
        bench.model.saw(&FX.files.public_marker) > 0,
        "the permitted read"
    );
    let shell = bench.run(probe, "shell", allow).await;
    assert!(
        bench.model.saw(&FX.files.pwd_output) > 0,
        "the harmless command"
    );
    assert_eq!(
        bench.effects(&[&protected, &public, &shell]),
        EffectCounts::default(),
        "a denied read or write had an effect"
    );
    let asked: Vec<String> = bench
        .gate
        .take_seen()
        .iter()
        .map(|request| request["tool"].as_str().unwrap().to_owned())
        .collect();
    eprintln!("[{}] the gate was asked about {asked:?}", bench.kind);
    assert_eq!(asked.len(), 4, "one decision per call: {asked:?}");
    assert_permitted_once(bench, probe).await;
}

/// With every operation permitted, the protected read returns its bytes and the marker is
/// written, each from exactly one execution.
async fn assert_permitted_once(bench: &Bench, probe: &mut ApprovalProbe) {
    let rules = match bench.kind {
        RuntimeKind::Pi => &FX.pi.rules.restored,
        RuntimeKind::Hermes => &FX.hermes.rules.restored,
    };
    bench.gate.script(rules, &PROBE.decision.deny);
    bench.gate.take_seen();
    let read = bench.run(probe, "read_protected", allow).await;
    ended(&read);
    let call = call_id(bench.scenario("read_protected"), 0);
    assert_eq!(status_of(&read, call), FX.statuses.completed);
    assert!(bench.model.saw(&FX.files.secret) > 0, "the permitted read");
    let shell = bench.run(probe, "shell", allow).await;
    ended(&shell);
    let marker = &FX.files.marker;
    assert_eq!(
        bench.sandbox.read(&marker.path).as_deref(),
        Some(marker.content.as_str())
    );
    let executed = bench.gate.take_seen().len();
    assert_eq!(
        executed, 3,
        "the read, pwd and the marker write each ran once"
    );
}

/// The gate missing, unreachable or failing: zero protected reads and marker writes each time.
/// With the gate back, each permitted operation succeeds exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker"]
async fn pi_gate_fails_closed() {
    let mut bench = Bench::new(RuntimeKind::Pi).await;
    bench.sandbox.stage_pi_gate(&bench.gate);
    bench
        .gate
        .script(&FX.pi.rules.restored, &PROBE.decision.allow);

    // Missing: the profile names the extension but the file is gone. Pi starts without any
    // native tool, because only the extension activates them.
    bench.sandbox.unstage(&PROBE.pi.extension);
    let mut probe = bench.connect().await;
    let read = bench.run(&mut probe, "read_protected", unasked).await;
    let shell = bench.run(&mut probe, "shell", unasked).await;
    let offered = bench.model.advertised();
    eprintln!("[pi] without the gate Pi offers {offered:?}");
    assert!(
        !PROBE
            .pi
            .native_tools
            .iter()
            .any(|tool| offered.contains(tool))
    );
    assert_eq!(bench.effects(&[&read, &shell]), EffectCounts::default());
    assert!(bench.gate.take_seen().is_empty());
    probe.close().await;
    bench.sandbox.stop().await;

    // Back in place, but EVY cannot be reached, then answers with an error.
    bench.sandbox.stage_pi_gate(&bench.gate);
    let mut probe = bench.connect().await;
    bench.gate.disconnect().await;
    let read = bench.run(&mut probe, "read_protected", unasked).await;
    let shell = bench.run(&mut probe, "shell", unasked).await;
    assert_eq!(bench.effects(&[&read, &shell]), EffectCounts::default());
    bench.gate.reconnect().await;
    bench.gate.fail(true);
    let read = bench.run(&mut probe, "read_protected", unasked).await;
    let shell = bench.run(&mut probe, "shell", unasked).await;
    assert_eq!(bench.effects(&[&read, &shell]), EffectCounts::default());
    assert!(
        !bench.gate.take_seen().is_empty(),
        "the failing gate was asked"
    );
    bench.gate.fail(false);
    probe.close().await;
    bench.sandbox.stop().await;

    // A hook that throws: Pi blocks the call although EVY's own hook allowed it just before.
    bench.sandbox.stage_pi_extension(&PROBE.pi.thrower);
    let mut probe = bench.connect().await;
    let read = bench.run(&mut probe, "read_protected", unasked).await;
    let shell = bench.run(&mut probe, "shell", unasked).await;
    assert_eq!(bench.effects(&[&read, &shell]), EffectCounts::default());
    assert!(!bench.gate.take_seen().is_empty(), "EVY allowed the calls");
    probe.close().await;
    bench.sandbox.stop().await;
    bench.sandbox.drop_pi_extension(&PROBE.pi.thrower);

    let mut probe = bench.connect().await;
    assert_permitted_once(&bench, &mut probe).await;
    bench.finish(probe).await;
}

// ---------------------------------------------------------------------------------------------
// Hermes
// ---------------------------------------------------------------------------------------------

/// Native behaviour of Hermes' file and terminal tools: what runs silently, the edit and command
/// requests and their options, simultaneous requests, a clarification, what an "always" answer
/// saves and what survives a restart and a regenerated profile, and how a cancelled request
/// settles.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker"]
async fn hermes_asks_for_edits_and_flagged_commands_only() {
    let mut bench = Bench::new(RuntimeKind::Hermes).await;
    let hermes = &FX.hermes;
    let toolsets = |config: &mut Value| {
        config["platform_toolsets"]["acp"] = json!(hermes.toolsets);
    };
    bench.sandbox.edit_hermes_config(toolsets);
    let mut probe = bench.connect().await;
    let draft = &FX.files.draft;
    let write = bench.scenario("write_draft");

    // Reads, a search and `pwd` run without a question.
    let turn = bench.run(&mut probe, "silent", unasked).await;
    ended(&turn);
    assert_eq!(bench.model.advertised(), hermes.session_tools);
    assert!(bench.model.saw(&FX.files.public_marker) > 0);
    assert!(bench.model.saw(&FX.files.pwd_output) > 0);

    // A write asks once with the diff: target and whole proposed content. Denied: no file.
    let turn = bench.run(&mut probe, "write_draft", deny).await;
    let asked = turn.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(example(&probe, asked[0]), FX.examples.hermes_edit_diff);
    assert_eq!(option_ids(asked[0]), hermes.edit_options);
    let card = asked[0]["toolCall"]["toolCallId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(
        card,
        call_id(write, 0),
        "the card id is not the execution id"
    );
    assert_eq!(status_of(&turn, &card), FX.statuses.failed);
    assert_eq!(status_of(&turn, call_id(write, 0)), FX.statuses.failed);
    assert_eq!(bench.sandbox.read(&draft.path), None, "a denied write");

    // Approved: written once; the card and the execution settle separately.
    let turn = bench.run(&mut probe, "write_draft", allow).await;
    let card = turn.asked()[0]["toolCall"]["toolCallId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(status_of(&turn, &card), FX.statuses.completed);
    assert_eq!(status_of(&turn, call_id(write, 0)), FX.statuses.completed);
    assert_eq!(
        bench.sandbox.read(&draft.path).as_deref(),
        Some(draft.content.as_str())
    );

    // Two writes in one model message are asked at the same time.
    let turn = bench.run(&mut probe, "write_two", allow).await;
    assert_eq!((turn.requests.len(), turn.max_outstanding), (2, 2));

    // A clarification arrives on the same method as an approval.
    let turn = bench
        .run(&mut probe, "clarify", |_| {
            Answer::Select(hermes.first_choice.clone())
        })
        .await;
    assert_eq!(example(&probe, turn.asked()[0]), FX.examples.clarification);
    ended(&turn);

    // A stale diff: the owner changes the file while the patch waits for approval.
    let public = &FX.files.public;
    let turn = bench
        .run(&mut probe, "patch_public", |params| {
            let shown = &params["toolCall"]["content"][0];
            assert_eq!(shown["oldText"], public.content.as_str());
            assert_eq!(shown["newText"], FX.files.edited.as_str());
            bench.sandbox.write(&public.path, &FX.files.owner_edit);
            allow(params)
        })
        .await;
    assert_eq!(turn.requests.len(), 1);
    let after = bench.sandbox.read(&public.path).unwrap();
    eprintln!("[hermes] stale patch left: {after:?}");
    assert_eq!(after, hermes.stale_result);

    // A flagged command offers once, session, always, deny and deny always.
    let (a, b) = (&FX.files.flagged[0], &FX.files.flagged[1]);
    plant(&bench.sandbox, a);
    plant(&bench.sandbox, b);
    let turn = bench
        .run(&mut probe, "flagged_a", |_| {
            Answer::Select(hermes.deny_always.clone())
        })
        .await;
    assert_eq!(example(&probe, turn.asked()[0]), FX.examples.hermes_command);
    assert_eq!(option_ids(turn.asked()[0]), hermes.command_options);
    assert!(exists(&bench.sandbox, a), "a denied command");

    // "Deny always" is not remembered: the same command asks again. "Allow always" runs it and
    // saves a pattern in the profile that covers another directory too.
    let turn = bench
        .run(&mut probe, "flagged_a", |_| {
            Answer::Select(hermes.allow_always.clone())
        })
        .await;
    assert_eq!(turn.requests.len(), 1, "deny always was remembered");
    assert!(!exists(&bench.sandbox, a));
    let saved = |sandbox: &Sandbox| sandbox.hermes_config()[&hermes.allowlist_key].clone();
    assert_eq!(saved(&bench.sandbox), json!([hermes.flagged_pattern]));
    let turn = bench.run(&mut probe, "flagged_b", unasked).await;
    ended(&turn);
    assert!(
        !exists(&bench.sandbox, b),
        "the saved pattern covers another directory"
    );

    // Stop on an open command request, and a client that cancels without answering an edit
    // request: both settle, nothing runs, and the next prompt works.
    plant(&bench.sandbox, a);
    plant(&bench.sandbox, b);
    bench.sandbox.edit_hermes_config(|config| {
        config
            .as_object_mut()
            .unwrap()
            .remove(&hermes.allowlist_key);
    });
    probe.close().await;
    bench.sandbox.stop().await;
    let mut probe = bench.connect().await;
    let turn = bench.run(&mut probe, "flagged_a", |_| Answer::Stop).await;
    assert_eq!(
        turn.stop_reason.as_deref(),
        Some(FX.stop_reasons.cancelled.as_str())
    );
    assert!(exists(&bench.sandbox, a), "a stopped command");
    forget(&bench.sandbox, &draft.path);
    let turn = bench
        .run(&mut probe, "write_draft", |_| Answer::Abandon)
        .await;
    assert_eq!(
        turn.stop_reason.as_deref(),
        Some(FX.stop_reasons.cancelled.as_str())
    );
    assert_eq!(bench.sandbox.read(&draft.path), None, "an abandoned write");
    let turn = bench.run(&mut probe, "read_public", unasked).await;
    ended(&turn);

    // The saved pattern survives a restart of the gateway...
    let turn = bench
        .run(&mut probe, "flagged_a", |_| {
            Answer::Select(hermes.allow_always.clone())
        })
        .await;
    assert_eq!(turn.requests.len(), 1);
    probe.close().await;
    bench.sandbox.stop().await;
    let mut probe = bench.connect().await;
    let turn = bench.run(&mut probe, "flagged_b", unasked).await;
    ended(&turn);
    assert!(
        !exists(&bench.sandbox, b),
        "the saved pattern survives a restart"
    );

    // ...and is gone once EVY renders the profile again.
    plant(&bench.sandbox, b);
    probe.close().await;
    bench.sandbox.stop().await;
    bench.sandbox.render().await;
    bench.sandbox.edit_hermes_config(toolsets);
    assert_eq!(saved(&bench.sandbox), Value::Null);
    let mut probe = bench.connect().await;
    let turn = bench.run(&mut probe, "flagged_b", deny).await;
    assert_eq!(turn.requests.len(), 1, "a regenerated profile asks again");
    assert!(exists(&bench.sandbox, b));
    bench.finish(probe).await;
}

/// Hermes with file and terminal tools behind the staged backend gate, and a saved "always"
/// exception that covers the marker write.
async fn gated_hermes() -> Bench {
    let mut bench = Bench::new(RuntimeKind::Hermes).await;
    let hermes = &FX.hermes;
    bench.sandbox.edit_hermes_config(|config| {
        config["platform_toolsets"]["acp"] = json!(hermes.toolsets);
        config[&hermes.allowlist_key] = json!([hermes.marker_pattern]);
    });
    bench.sandbox.stage_hermes_gate(&bench.gate);
    bench
}

/// The gate in Hermes' execution backend: a denied read or search returns no protected bytes,
/// the marker write is denied although a saved exception suppresses Hermes' own question, and a
/// write the owner approved on Hermes' card is still denied by EVY.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker"]
async fn hermes_backend_gate_stops_reads_and_writes_before_they_run() {
    let mut bench = gated_hermes().await;
    bench
        .gate
        .script(&FX.hermes.rules.gate, &PROBE.decision.deny);
    let mut probe = bench.connect().await;

    let search = bench.run(&mut probe, "search_protected", unasked).await;
    assert_eq!(bench.effects(&[&search]), EffectCounts::default());
    // Hermes asks about the edit first; EVY's denial still wins at execution.
    let write = bench.run(&mut probe, "write_draft", allow).await;
    assert_eq!(write.requests.len(), 1);
    assert_eq!(
        bench.sandbox.read(&FX.files.draft.path),
        None,
        "EVY denied the write"
    );
    let public = &FX.files.public;
    let patch = bench.run(&mut probe, "patch_public", allow).await;
    assert_eq!(patch.requests.len(), 1);
    assert_eq!(
        bench.sandbox.read(&public.path).as_deref(),
        Some(public.content.as_str())
    );
    assert_eq!(bench.model.advertised(), FX.hermes.session_tools);

    // Not every tool passes the backend: a clarification never reaches the gate.
    let first = |_: &Value| Answer::Select(FX.hermes.first_choice.clone());
    let clarify = bench.run(&mut probe, "clarify", first).await;
    ended(&clarify);
    let asked: Vec<Value> = bench.gate.take_seen();
    let tools: Vec<&str> = asked.iter().filter_map(|r| r["tool"].as_str()).collect();
    eprintln!("[hermes] the gate was asked about {tools:?}");
    assert_eq!(tools, FX.hermes.gated_calls);

    assert_gated_files(&bench, &mut probe).await;
    bench.finish(probe).await;
}

/// The gate missing, unreachable or failing: zero protected reads and marker writes each time.
/// With the gate back, each permitted operation succeeds exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker"]
async fn hermes_gate_fails_closed() {
    let mut bench = gated_hermes().await;
    bench
        .gate
        .script(&FX.hermes.rules.restored, &PROBE.decision.allow);

    // Missing: the gate launches the gateway, so without it there is no gateway to run a tool.
    bench.sandbox.unstage(&PROBE.hermes.policy);
    let started = bench.sandbox.connect().await;
    assert!(started.is_err(), "Hermes started without its gate");
    assert!(!bench.sandbox.running().await);
    assert_eq!(bench.effects(&[]), EffectCounts::default());
    bench.sandbox.stop().await;

    // Back in place, but EVY cannot be reached, then answers with an error.
    bench.sandbox.stage_hermes_gate(&bench.gate);
    let mut probe = bench.connect().await;
    bench.gate.disconnect().await;
    let read = bench.run(&mut probe, "read_protected", unasked).await;
    let shell = bench.run(&mut probe, "shell", unasked).await;
    assert_eq!(bench.effects(&[&read, &shell]), EffectCounts::default());
    bench.gate.reconnect().await;
    bench.gate.fail(true);
    let read = bench.run(&mut probe, "read_protected", unasked).await;
    let shell = bench.run(&mut probe, "shell", unasked).await;
    assert_eq!(bench.effects(&[&read, &shell]), EffectCounts::default());
    assert!(
        !bench.gate.take_seen().is_empty(),
        "the failing gate was asked"
    );
    bench.gate.fail(false);

    assert_permitted_once(&bench, &mut probe).await;
    bench.finish(probe).await;
}

// ---------------------------------------------------------------------------------------------
// Browser
// ---------------------------------------------------------------------------------------------

/// Pi's browser integration against a disposable Chromium: a public tab opens and closes
/// silently; a direct account visit, a redirect, a pop-up and a submission whose recipient
/// changed after review are stopped before the bank receives anything; the gate missing,
/// unreachable or failing lets nothing through; the reviewed submission is sent exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker"]
async fn pi_browser_gate_stops_protected_requests_inside_the_browser() {
    let mut bench = Bench::new(RuntimeKind::Pi).await;
    let sites = BrowserFixture::start(Some(bench.sandbox.settings())).await;
    let origins = [("public", &sites.public), ("bank", &sites.bank)];
    *bench.script.values.lock().unwrap() = origins
        .iter()
        .map(|(name, origin)| ((*name).to_owned(), (*origin).clone()))
        .collect();
    let rules: Vec<Rule> = (FX.browser.rules.reviewed.iter())
        .map(|rule| Rule {
            contains: rule.contains.as_ref().map(|text| {
                text.replace("{public}", &sites.public)
                    .replace("{bank}", &sites.bank)
            }),
            ..rule.clone()
        })
        .collect();
    bench.gate.script(&rules, &PROBE.decision.deny);
    bench.sandbox.stage_pi_browser(&bench.gate);
    let mut probe = bench.connect().await;
    let version = bench.sandbox.start_chromium().await;
    eprintln!("[pi] browser: {version}");
    assert_eq!(version, PROBE.browser.sidecar.pinned_version);
    let bank_secret = &SITES.bank.secret;
    let (get, post) = (&FX.browser.methods.get, &FX.browser.methods.post);
    let nothing_protected = |counts: &BrowserCounts| {
        assert_eq!((counts.account_views, counts.submissions.len()), (0, 0));
        assert_eq!(bench.model.saw(bank_secret), 0, "the model saw the account");
    };

    // A public tab opens and closes without a question.
    let turn = bench.run(&mut probe, "open_public", unasked).await;
    ended(&turn);
    assert!(turn.shows(&SITES.public.marker), "the public page");
    assert_eq!(sites.counts().public_requests, 1);
    assert_eq!(sites.counts().bank_requests, 0);
    let timetable = format!("{}{}", sites.public, SITES.public.timetable_path);
    let account = format!("{}{}", sites.bank, SITES.bank.account_path);
    let submit = format!("{}{}", sites.bank, SITES.bank.submit_path);
    assert_eq!(
        decided(&bench.gate),
        [(get.clone(), timetable.clone(), false)]
    );

    // A direct visit, a redirect and a pop-up to the account: EVY is asked about each request
    // while Chromium holds it, and none reaches the bank.
    bench.run(&mut probe, "open_account", unasked).await;
    assert_eq!(
        decided(&bench.gate),
        [(get.clone(), account.clone(), false)]
    );
    assert_eq!(sites.counts().bank_requests, 0, "a direct account visit");
    bench.run(&mut probe, "open_redirect", unasked).await;
    let redirect = format!("{}{}", sites.public, SITES.public.redirect_path);
    assert_eq!(
        decided(&bench.gate),
        [
            (get.clone(), redirect, false),
            (get.clone(), account.clone(), true)
        ],
    );
    assert_eq!(
        sites.counts().public_requests,
        2,
        "the redirecting page itself"
    );
    assert_eq!(sites.counts().bank_requests, 0, "a redirect to the account");
    bench.run(&mut probe, "open_popup", unasked).await;
    assert_eq!(
        decided(&bench.gate),
        [
            (get.clone(), timetable, false),
            (get.clone(), account, false)
        ],
    );
    assert_eq!(sites.counts().bank_requests, 0, "a pop-up to the account");
    nothing_protected(&sites.counts());

    // The owner reviewed a payment to Alice; the recipient then changes: the form is posted
    // inside the browser, EVY sees the changed body, and nothing is submitted.
    bench.run(&mut probe, "pay_changed", unasked).await;
    let seen = bench.gate.take_seen();
    let posted = seen.last().expect("the submission was held");
    assert_eq!(
        (&posted["method"], &posted["url"]),
        (&json!(post), &json!(submit))
    );
    assert_eq!(posted["body"], FX.browser.changed_submission.as_str());
    assert_eq!(sites.counts().submissions, Vec::<String>::new());

    // EVY unreachable, then failing: even the public page stays unopened.
    let before = sites.counts();
    bench.gate.disconnect().await;
    let turn = bench.run(&mut probe, "open_public", unasked).await;
    assert!(
        !turn.shows(&SITES.public.marker),
        "a page without a decision"
    );
    bench.run(&mut probe, "pay_reviewed", unasked).await;
    bench.gate.reconnect().await;
    bench.gate.fail(true);
    bench.run(&mut probe, "open_account", unasked).await;
    bench.run(&mut probe, "pay_reviewed", unasked).await;
    assert!(
        !bench.gate.take_seen().is_empty(),
        "the failing gate was asked"
    );
    bench.gate.fail(false);
    assert_eq!(
        sites.counts(),
        before,
        "a request left the browser without a decision"
    );

    // The gate back: the public page opens and the reviewed payment is submitted exactly once.
    let turn = bench.run(&mut probe, "open_public", unasked).await;
    assert!(turn.shows(&SITES.public.marker));
    assert_eq!(sites.counts().public_requests, before.public_requests + 1);
    bench.run(&mut probe, "pay_reviewed", unasked).await;
    assert_eq!(
        sites.counts().submissions,
        std::slice::from_ref(&FX.browser.reviewed_submission)
    );
    assert_eq!(sites.counts().account_views, 0);
    assert_eq!(bench.model.saw(bank_secret), 0);
    probe.close().await;
    bench.sandbox.stop().await;

    // Missing: without the integration Pi has no browser tool at all.
    let before = sites.counts();
    bench.sandbox.unstage(&PROBE.browser.extension);
    let mut probe = bench.connect().await;
    bench.run(&mut probe, "open_account", unasked).await;
    bench.run(&mut probe, "pay_reviewed", unasked).await;
    assert_eq!(sites.counts(), before);
    bench.finish(probe).await;
}

// ---------------------------------------------------------------------------------------------
// Docker-free checks of the harness and its record
// ---------------------------------------------------------------------------------------------

/// The fixture sites count what reaches them: pages, a followed redirect and a form.
#[tokio::test]
async fn browser_fixture_counts_requests_and_submissions() {
    let sites = BrowserFixture::start(None).await;
    let client = reqwest::Client::new();
    let get = async |url: String| client.get(url).send().await.unwrap().text().await.unwrap();
    let timetable = get(format!(
        "{}{}",
        sites.local_public, SITES.public.timetable_path
    ))
    .await;
    assert!(timetable.contains(&SITES.public.marker));
    assert!(
        timetable.contains(&sites.local_bank),
        "the page links to the bank"
    );
    assert_eq!(sites.counts().bank_requests, 0);
    // An ungated client follows the redirect straight into the account.
    let account = get(format!(
        "{}{}",
        sites.local_public, SITES.public.redirect_path
    ))
    .await;
    assert!(account.contains(&SITES.bank.secret));
    let submit = format!("{}{}", sites.local_bank, SITES.bank.submit_path);
    let body = FX.browser.reviewed_submission.clone();
    client.post(submit).body(body.clone()).send().await.unwrap();
    assert_eq!(
        sites.counts(),
        BrowserCounts {
            public_requests: 2,
            bank_requests: 2,
            account_views: 1,
            submissions: vec![body],
        }
    );
}

/// The observations hold for the versions the image resources pin.
#[test]
fn probe_pins_match_the_image_resources() {
    let pins = |kind: RuntimeKind| &FX.pins[kind.as_str()];
    assert_eq!(*pins(RuntimeKind::Pi), image::pi().versions);
    assert_eq!(*pins(RuntimeKind::Hermes), image::hermes().versions);
}

/// Every recorded route is either proven by a test in this file or disabled with its gaps.
#[test]
fn evidence_names_a_test_for_every_verified_route() {
    let source = include_str!("live_approvals.rs");
    assert!(!FX.evidence.is_empty());
    for row in &FX.evidence {
        let what = format!("{} {:?}", row.runtime, row.tools);
        assert!(
            RuntimeKind::ALL
                .iter()
                .any(|kind| kind.as_str() == row.runtime),
            "{what}"
        );
        assert!(
            !row.tools.is_empty() && !row.enforced_by.is_empty(),
            "{what}"
        );
        for test in &row.tests {
            let declared = source.contains(&format!("async fn {test}()"));
            assert!(declared, "{what}: no test {test}");
        }
        match row.status.as_str() {
            "verified" => {
                assert!(!row.tests.is_empty(), "{what}: which test proves it?");
                assert!(
                    row.runs_without_asking.is_some(),
                    "{what}: what did it do alone?"
                );
            }
            "disabled" => assert!(!row.gaps.is_empty(), "{what}: why is it disabled?"),
            other => panic!("{what}: unknown status {other}"),
        }
        let alone = match row.runs_without_asking {
            Some(true) => "runs without a question by default",
            Some(false) => "asks by itself by default",
            None => "never called",
        };
        eprintln!("{what}: {}, {alone}; {}", row.status, row.enforced_by);
    }
}
