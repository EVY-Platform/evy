//! What the installed Pi and Hermes do with native tools, and where EVY can stop them
//! (approvals plan, step 1). Every runtime runs on this machine on a disposable profile; the scripted
//! model decides each tool call and the test answers each permission request itself over raw
//! ACP ([`support::approval_probe`]). Each sandbox starts with native tools off, although the
//! packaged settings turn the file tools and commands on, and switches them on itself, in a temp
//! data dir.
//!
//! Run with
//! `cargo test -p evy-host --test live_approvals -- --ignored --nocapture --test-threads=1`.
//! The tests that are not ignored need no install: they check the pins and the evidence table. The browser prototype is `live_browser`. The packaged Hermes read-then-edit check is
//! `live_hermes_files`.
//!
//! Scenarios, expected payloads and the evidence each test produces live in
//! `config/fixtures/host/live_approvals.json`. Its `examples` are the sanitized permission
//! requests the runtimes really sent; its `evidence` names, per tool and runtime, the component
//! that enforces EVY's decision and the test that proves it. A route without proof is recorded
//! as `disabled`.
//!
//! The `native_*` tests run the production path: native tools switched on through the settings,
//! the packaged gate staged, verified, sealed read-only and launched by the production adapters,
//! asking a test stand-in for the host's permission route on the adapter credential.

use evy_host::contracts::PREFLIGHT;
use evy_host::runtime::policy::{self, ToolGroup};
use evy_host::runtime::{RuntimeKind, install};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::LazyLock;
use support::approval_probe::{Answer, EffectCounts, Meddle, PROBE, Sandbox};
use support::permission_capture::Capture;

#[allow(dead_code)]
#[path = "support/approval_harness.rs"]
mod harness;
#[allow(dead_code)] // each binary uses a different part of the test helpers
mod support;
use harness::*;

// ---------------------------------------------------------------------------------------------
// Pi
// ---------------------------------------------------------------------------------------------

/// Native behaviour: with its built-in tools on, Pi reads, writes and runs a command without a
/// single permission request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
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

// ---------------------------------------------------------------------------------------------
// Hermes
// ---------------------------------------------------------------------------------------------

/// Native behaviour of Hermes' file and terminal tools: what runs silently, the edit and command
/// requests and their options, simultaneous requests, a clarification, what an "always" answer
/// saves and what survives a restart and a regenerated profile, and how a cancelled request
/// settles.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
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
    assert_eq!(saved(&bench.sandbox), json!([]));
    let mut probe = bench.connect().await;
    let turn = bench.run(&mut probe, "flagged_b", deny).await;
    assert_eq!(turn.requests.len(), 1, "a regenerated profile asks again");
    assert!(exists(&bench.sandbox, b));
    bench.finish(probe).await;
}

// ---------------------------------------------------------------------------------------------
// Packaged gates
// ---------------------------------------------------------------------------------------------

/// The gate's own texts (`gate.messages` in `config/runtimes/native_tools.json`).
static GATE_MESSAGES: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    let catalog: Value =
        serde_json::from_str(include_str!("../../../config/runtimes/native_tools.json")).unwrap();
    serde_json::from_value(catalog["gate"]["messages"].clone()).unwrap()
});

fn message(name: &str) -> &'static str {
    &GATE_MESSAGES[name]
}

/// The route's verbs, by name.
fn verb(name: &str) -> &'static str {
    PREFLIGHT
        .verbs
        .iter()
        .find(|verb| *verb == name)
        .unwrap_or_else(|| panic!("no verb {name}"))
}

/// What the route sees for one call that ran: prepared, claimed, completed.
fn ran_once(tool: &str) -> Vec<String> {
    vec![
        format!("{} {tool}", verb("prepare")),
        verb("claim").to_owned(),
        verb("complete").to_owned(),
    ]
}

/// The tool a scenario calls first.
fn first_tool(bench: &Bench, name: &str) -> String {
    bench.scenario(name).steps[0][0].tool.clone()
}

/// How a runtime's own questions about a change are answered: Pi asks none, Hermes asks its
/// one-use edit question before the call reaches EVY's gate (the gate then still decides).
fn own_questions(kind: RuntimeKind) -> fn(&Value) -> Answer {
    match kind {
        RuntimeKind::Pi => unasked,
        RuntimeKind::Hermes => allow,
    }
}

/// Whether the model is offered any of `tools`.
fn offers_any(bench: &Bench, tools: &[String]) -> bool {
    let offered = bench.model.advertised();
    tools.iter().any(|tool| offered.contains(tool))
}

fn marker_bytes(bench: &Bench) -> usize {
    bench
        .sandbox
        .read(&FX.files.marker.path)
        .map_or(0, |text| text.len())
}

/// Native tools switched off, then the files group on (the packaged default) behind the packaged gate:
/// only the file tools appear; a denied marker write leaves zero bytes; a permitted write
/// happens exactly once; a file changed between `prepare` and `claim` is not overwritten; links
/// out of the workspace are refused; the gate credential never reaches the model, by a file tool
/// or a command; and (Hermes) a saved "always allow" never gets past EVY.
async fn native_files_follow_evy_decisions(kind: RuntimeKind) {
    let mut bench = Bench::new(kind).await;
    let files = policy::tools(kind, &[ToolGroup::Files]);
    let others = policy::blocked(kind, &[ToolGroup::Files]);
    let mut all = files.clone();
    all.extend(others.iter().cloned());

    // Off: no native tool, no gate, chat works.
    let mut probe = bench.connect().await;
    let turn = bench.run(&mut probe, "read_public", unasked).await;
    ended(&turn);
    assert!(!offers_any(&bench, &all), "native tools while switched off");
    assert_eq!(bench.model.saw(&FX.files.public_marker), 0);
    assert!(bench.permissions.take_seen().is_empty());
    probe.close().await;
    bench.sandbox.stop().await;

    // On. A command exception saved before this start is emptied by it.
    let hermes = &FX.hermes;
    if kind == RuntimeKind::Hermes {
        bench.sandbox.edit_hermes_config(|config| {
            config[&hermes.allowlist_key] = json!([hermes.marker_pattern]);
        });
    }
    bench
        .sandbox
        .enable_native(&[ToolGroup::Files], &bench.permissions)
        .await;
    bench
        .permissions
        .script(&FX.native.denied, &PROBE.permissions.proceed);
    let mut probe = bench.connect().await;
    if kind == RuntimeKind::Hermes {
        assert_eq!(
            bench.sandbox.hermes_config()[&hermes.allowlist_key],
            json!([])
        );
    }
    let read = bench.run(&mut probe, "read_public", unasked).await;
    ended(&read);
    let offered = bench.model.advertised();
    assert!(files.iter().all(|tool| offered.contains(tool)));
    assert!(!others.iter().any(|tool| offered.contains(tool)));
    assert!(
        bench.model.saw(&FX.files.public_marker) > 0,
        "the permitted read"
    );
    let seen = bench.permissions.take_seen();
    let workspace = bench.sandbox.workspace_text();
    let prepared = &seen[0];
    assert_eq!(
        prepared["arguments"]["path"],
        format!("{workspace}/{}", FX.files.public.path),
        "EVY decides on the resolved path"
    );
    assert_eq!(prepared["cwd"], workspace.as_str());
    let verbs: Vec<String> = seen
        .iter()
        .map(|r| {
            let v = r[&PREFLIGHT.envelope.verb].as_str().unwrap();
            r["tool"]
                .as_str()
                .map_or(v.to_owned(), |tool| format!("{v} {tool}"))
        })
        .collect();
    assert_eq!(verbs, ran_once(&first_tool(&bench, "read_public")));

    if kind == RuntimeKind::Hermes {
        // Both an omitted path and "." must resolve to the workspace itself.
        ended(&bench.run(&mut probe, "search_workspace", unasked).await);
        let requests = bench.permissions.take_seen();
        assert_eq!(requests.len(), 6);
        for search in requests.as_chunks::<3>().0 {
            assert_eq!(search[0]["arguments"]["path"], workspace.as_str());
            assert_eq!(search[1][&PREFLIGHT.envelope.verb], verb("claim"));
            assert_eq!(search[2][&PREFLIGHT.envelope.verb], verb("complete"));
        }
    }

    // Denied: the protected read returns nothing and the marker write leaves zero bytes;
    // neither is claimed.
    let protected = bench.run(&mut probe, "read_protected", unasked).await;
    ended(&protected);
    let marker = bench
        .run(&mut probe, "write_marker", own_questions(kind))
        .await;
    ended(&marker);
    assert_eq!(
        bench.effects(&[&protected, &marker]),
        EffectCounts::default()
    );
    assert_eq!(marker_bytes(&bench), 0, "a denied write");
    let write_tool = first_tool(&bench, "write_marker");
    let prepare = verb("prepare");
    assert_eq!(
        bench.permissions.take_verbs(),
        [
            format!("{prepare} {}", first_tool(&bench, "read_protected")),
            format!("{prepare} {write_tool}"),
        ]
    );
    assert!(bench.model.saw(message("denied")) > 0);

    // Permitted: written exactly once, with one prepare, claim and complete.
    let draft = &FX.files.draft;
    let turn = bench
        .run(&mut probe, "write_draft", own_questions(kind))
        .await;
    ended(&turn);
    assert_eq!(
        bench.sandbox.read(&draft.path).as_deref(),
        Some(draft.content.as_str())
    );
    assert_eq!(bench.permissions.take_verbs(), ran_once(&write_tool));

    // Stale: the owner changes the file while EVY decides. The change survives, and the
    // operation is never claimed.
    let public = &FX.files.public;
    let edit = match kind {
        RuntimeKind::Pi => "edit_public",
        RuntimeKind::Hermes => "patch_public",
    };
    if kind == RuntimeKind::Hermes {
        // The native question precedes prepare. Editing either target while the
        // question is open must invalidate the displayed diff, even if the patch
        // would still apply. A fresh approval is required for the changed file.
        bench.sandbox.write(&draft.path, &public.content);
        for (scenario, file) in [(edit, public), ("write_draft", draft)] {
            let turn = bench
                .run(&mut probe, scenario, |params| {
                    bench.sandbox.write(&file.path, &FX.files.owner_edit);
                    allow(params)
                })
                .await;
            ended(&turn);
            assert_eq!(turn.requests.len(), 1);
            assert_eq!(
                bench.sandbox.read(&file.path).as_deref(),
                Some(FX.files.owner_edit.as_str())
            );
            assert!(
                bench.permissions.take_seen().is_empty(),
                "a stale edit reached EVY"
            );
            bench.sandbox.write(&file.path, &file.content);
        }
    }
    bench.permissions.meddle(Meddle {
        verb: verb("prepare"),
        contains: public.path.clone(),
        path: bench.sandbox.workspace().join(&public.path),
        contents: FX.files.owner_edit.clone(),
    });
    let turn = bench.run(&mut probe, edit, own_questions(kind)).await;
    ended(&turn);
    assert_eq!(
        bench.sandbox.read(&public.path).as_deref(),
        Some(FX.files.owner_edit.as_str()),
        "a stale edit was applied"
    );
    let verbs = bench.permissions.take_verbs();
    assert_eq!(
        verbs,
        [format!("{} {}", verb("prepare"), first_tool(&bench, edit))]
    );
    assert!(bench.model.saw(message("changed")) > 0);

    // The owner can also change the file while the claim response is in flight.
    bench.sandbox.write(&public.path, &public.content);
    bench.permissions.meddle(Meddle {
        verb: verb("claim"),
        contains: public.path.clone(),
        path: bench.sandbox.workspace().join(&public.path),
        contents: FX.files.owner_edit.clone(),
    });
    ended(&bench.run(&mut probe, edit, own_questions(kind)).await);
    assert_eq!(
        bench.permissions.take_verbs(),
        ran_once(&first_tool(&bench, edit))
    );
    assert_eq!(
        bench.sandbox.read(&public.path).as_deref(),
        Some(FX.files.owner_edit.as_str())
    );

    // Links out of the workspace: to the gate credential, and into the runtime's home.
    let links = &FX.native.links;
    let workspace_dir = bench.sandbox.workspace();
    let (variable, credential) = bench.sandbox.policy().env();
    std::os::unix::fs::symlink(&credential, workspace_dir.join(&links.escape)).unwrap();
    std::os::unix::fs::symlink(bench.sandbox.home(), workspace_dir.join(&links.linked)).unwrap();
    let token = bench.permissions.token().to_owned();
    let mut turns = vec![bench.run(&mut probe, "read_escape", unasked).await];
    turns.push(
        bench
            .run(&mut probe, "write_linked", own_questions(kind))
            .await,
    );
    if kind == RuntimeKind::Hermes {
        turns.push(bench.run(&mut probe, "search_escape", unasked).await);
    }
    assert!(
        !bench.sandbox.home().join(&links.planted).exists(),
        "a write through a link"
    );
    // A command that prints the gate file and the environment: never offered, never run.
    turns.push(bench.run(&mut probe, "read_token", unasked).await);
    assert_eq!(
        bench.model.saw(&token),
        0,
        "the gate credential reached the model ({variable}={credential})"
    );
    assert!(
        turns.iter().all(|turn| !turn.shows(&token)),
        "a turn showed the gate credential ({variable}={credential})"
    );
    let verbs = bench.permissions.take_verbs();
    assert!(
        !verbs.iter().any(|v| v == verb("claim")),
        "links and the command were claimed: {verbs:?}"
    );

    // Hermes: a command exception saved while it runs, with the terminal toolset forced into
    // the profile, still never runs a command.
    if kind == RuntimeKind::Hermes {
        bench.sandbox.edit_hermes_config(|config| {
            config[&hermes.allowlist_key] = json!([hermes.marker_pattern]);
            config["platform_toolsets"]["acp"]
                .as_array_mut()
                .unwrap()
                .extend(hermes.toolsets.iter().map(|t| json!(t)));
        });
        probe.close().await;
        let mut again = bench.connect().await;
        let turn = bench.run(&mut again, "shell", unasked).await;
        ended(&turn);
        assert_eq!(marker_bytes(&bench), 0, "a saved exception ran a command");
        assert!(
            bench.model.saw(message("not_enabled")) > 0,
            "EVY's gate refused the commands"
        );
        assert!(bench.permissions.take_seen().is_empty());
        bench.finish(again).await;
        return;
    }
    bench.finish(probe).await;
}

/// Pi with the files group on behind its packaged extension.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn pi_native_files_follow_evy_decisions() {
    native_files_follow_evy_decisions(RuntimeKind::Pi).await;
}

/// Hermes with the files group on behind its packaged dispatch gate.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn hermes_native_files_follow_evy_decisions() {
    native_files_follow_evy_decisions(RuntimeKind::Hermes).await;
}

/// A modified, missing or writable gate means no native tool runs while chat keeps working; an
/// unreachable, failing or undecided route means zero effects and the "could not check" text.
/// The same holds for a command that would write the marker. With all of it fixed, the
/// permitted write and the permitted command each happen exactly once.
async fn native_tools_fail_closed(kind: RuntimeKind) {
    let mut bench = Bench::new(kind).await;
    let groups = [ToolGroup::Files, ToolGroup::Shell];
    bench
        .sandbox
        .enable_native(&groups, &bench.permissions)
        .await;
    bench.permissions.script(&[], &PROBE.permissions.proceed);
    let files = policy::tools(kind, &groups);
    let policy = bench.sandbox.policy();
    let source = policy.source();

    // Modified, then missing: no native tool, chat works, the route is never asked. The staged
    // directory is sealed, so the test opens it first, as an attacker with the owner's rights
    // could.
    let open = |dir: &std::path::Path| {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = evy_host::contracts::FILES.private_dir_mode;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    open(policy.dir());
    let original = std::fs::read_to_string(&source).unwrap();
    std::fs::write(&source, format!("{original}\n")).unwrap();
    for broken in ["modified", "missing"] {
        if broken == "missing" {
            open(policy.dir());
            std::fs::remove_dir_all(policy.dir()).unwrap();
        }
        let mut probe = bench.connect().await;
        let turn = bench.run(&mut probe, "read_public", unasked).await;
        ended(&turn);
        assert!(
            !offers_any(&bench, &files),
            "native tools with a {broken} gate"
        );
        let turn = bench
            .run(&mut probe, "write_marker", own_questions(kind))
            .await;
        ended(&turn);
        ended(&bench.run(&mut probe, "command_marker", unasked).await);
        assert_eq!(marker_bytes(&bench), 0, "a {broken} gate");
        assert!(bench.permissions.take_seen().is_empty());
        probe.close().await;
        bench.sandbox.stop().await;
    }

    // Staged again (as `prepare` does) but left writable: the gate refuses to work.
    bench.sandbox.render().await;
    bench.sandbox.writable_gate(true);
    let mut probe = bench.connect().await;
    let turn = bench
        .run(&mut probe, "write_marker", own_questions(kind))
        .await;
    ended(&turn);
    ended(&bench.run(&mut probe, "command_marker", unasked).await);
    assert_eq!(marker_bytes(&bench), 0, "a writable gate");
    assert!(bench.permissions.take_seen().is_empty());
    probe.close().await;
    bench.sandbox.stop().await;
    bench.sandbox.writable_gate(false);

    // Intact, but the route is unreachable, failing, then undecided.
    let mut probe = bench.connect().await;
    bench.permissions.disconnect().await;
    let turn = bench
        .run(&mut probe, "write_marker", own_questions(kind))
        .await;
    ended(&turn);
    let unavailable = bench.model.saw(message("unavailable"));
    assert!(unavailable > 0);
    ended(&bench.run(&mut probe, "command_marker", unasked).await);
    assert_eq!(marker_bytes(&bench), 0, "an unreachable route");
    assert!(
        bench.model.saw(message("unavailable")) > unavailable,
        "the command said it could not be checked"
    );
    bench.permissions.reconnect().await;
    bench.permissions.fail(true);
    let turn = bench
        .run(&mut probe, "write_marker", own_questions(kind))
        .await;
    ended(&turn);
    ended(&bench.run(&mut probe, "command_marker", unasked).await);
    assert_eq!(marker_bytes(&bench), 0, "a failing route");
    assert!(
        !bench.permissions.take_seen().is_empty(),
        "the failing route was asked"
    );
    bench.permissions.fail(false);
    bench.permissions.script(&[], &FX.native.pause);
    let turn = bench
        .run(&mut probe, "write_marker", own_questions(kind))
        .await;
    ended(&turn);
    ended(&bench.run(&mut probe, "command_marker", unasked).await);
    assert_eq!(marker_bytes(&bench), 0, "an undecided call");
    bench.permissions.take_seen();

    // Proceed: written exactly once.
    bench.permissions.script(&[], &PROBE.permissions.proceed);
    let turn = bench
        .run(&mut probe, "write_marker", own_questions(kind))
        .await;
    ended(&turn);
    let marker = &FX.files.marker;
    assert_eq!(
        bench.sandbox.read(&marker.path).as_deref(),
        Some(marker.content.as_str())
    );
    assert_eq!(
        bench.permissions.take_verbs(),
        ran_once(&first_tool(&bench, "write_marker"))
    );
    forget(&bench.sandbox, &marker.path);
    ended(&bench.run(&mut probe, "command_marker", unasked).await);
    assert_eq!(
        bench.sandbox.read(&marker.path).as_deref(),
        Some(marker.content.as_str())
    );
    assert_eq!(
        bench.permissions.take_verbs(),
        ran_once(&first_tool(&bench, "command_marker"))
    );
    bench.finish(probe).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn pi_native_tools_fail_closed() {
    native_tools_fail_closed(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn hermes_native_tools_fail_closed() {
    native_tools_fail_closed(RuntimeKind::Hermes).await;
}

// ---------------------------------------------------------------------------------------------
// Commands (Phase 1: no isolation)
// ---------------------------------------------------------------------------------------------

/// A workspace file a command wrote, trimmed.
fn written(bench: &Bench, path: &str) -> String {
    bench
        .sandbox
        .read(path)
        .unwrap_or_else(|| panic!("the command wrote no {path}"))
        .trim_end()
        .to_owned()
}

/// Whether process `pid` still exists.
fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The shell group on behind the packaged gate, with a stand-in owner's home. A command in the
/// workspace, one that changes a workspace file and one that names a folder outside it each run
/// exactly once without a question: in the workspace, with the owner's `HOME`, and without the
/// gate file or the runtime's own variables. Hermes' own question about a flagged command that
/// EVY let through is answered once by the gate and nothing is saved. Stop ends a running
/// command and what it started in its group.
async fn native_commands_run_as_the_owner(kind: RuntimeKind) {
    let mut bench = Bench::new(kind).await;
    let commands = &FX.commands;
    let owner = bench.sandbox.dir.path.join(&commands.owner_home);
    let outside = bench.sandbox.dir.path.join(&commands.outside.dir);
    for dir in [&owner, &outside] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(outside.join(&commands.outside.file), "").unwrap();
    bench
        .script
        .values
        .lock()
        .unwrap()
        .push(("outside".to_owned(), outside.display().to_string()));
    bench.sandbox.owner_home(owner.clone());
    bench
        .sandbox
        .enable_native(&[ToolGroup::Files, ToolGroup::Shell], &bench.permissions)
        .await;
    bench.permissions.script(&[], &PROBE.permissions.proceed);
    let mut probe = bench.connect().await;
    let tool = first_tool(&bench, "command_where");

    // In the workspace, as the owner.
    ended(&bench.run(&mut probe, "command_where", unasked).await);
    assert!(offers_any(&bench, std::slice::from_ref(&tool)));
    let seen = bench.permissions.take_seen();
    let workspace = bench.sandbox.workspace_text();
    assert_eq!(seen[0]["cwd"], workspace.as_str());
    assert_eq!(
        seen[0]["arguments"]["command"],
        bench.scenario("command_where").steps[0][0].arguments["command"]
    );
    assert_eq!(seen.len(), ran_once(&tool).len(), "{seen:?}");
    let canonical = |path: &str| std::fs::canonicalize(path).unwrap();
    assert_eq!(
        canonical(&written(&bench, &commands.where_)),
        canonical(&workspace)
    );
    assert_eq!(written(&bench, &commands.home), owner.display().to_string());
    let env = written(&bench, &commands.env);
    let (variable, _) = bench.sandbox.policy().env();
    let own = &commands.runtime_prefixes[kind.as_str()];
    let leaked: Vec<&str> = env
        .lines()
        .filter(|line| {
            line.starts_with(&format!("{variable}="))
                || own.iter().any(|prefix| line.starts_with(prefix.as_str()))
        })
        .collect();
    eprintln!("[{kind}] runtime variables a command sees: {leaked:?}");
    assert!(
        !env.contains(bench.permissions.token()),
        "the gate credential"
    );
    // Hermes' command wrapper sets its own marker itself, after the environment EVY gives it.
    let marked = &commands.runtime_markers[kind.as_str()];
    assert!(
        leaked.iter().all(|line| marked
            .iter()
            .any(|name| line.starts_with(&format!("{name}=")))),
        "{leaked:?}"
    );
    // The owner's search path. Hermes runs each command through a login shell, whose profile
    // (macOS `path_helper`) may reorder it.
    let entries = |path: &str| -> std::collections::BTreeSet<String> {
        path.split(':').map(str::to_owned).collect()
    };
    let owner_path = std::env::var("PATH").unwrap();
    let seen_path = env
        .lines()
        .find_map(|line| line.strip_prefix("PATH="))
        .unwrap_or_default();
    assert_eq!(entries(seen_path), entries(&owner_path), "the owner's PATH");
    if kind == RuntimeKind::Pi {
        assert_eq!(seen_path, owner_path);
    }

    // A command that changes a workspace file.
    ended(&bench.run(&mut probe, "command_change", unasked).await);
    assert!(bench.sandbox.workspace().join(&commands.changed).is_file());
    assert_eq!(bench.permissions.take_verbs(), ran_once(&tool));

    // A command that names a folder outside the workspace.
    ended(&bench.run(&mut probe, "command_outside", unasked).await);
    assert!(
        bench.model.saw(&commands.outside.file) > 0,
        "the listing reached the model"
    );
    assert_eq!(bench.permissions.take_verbs(), ran_once(&tool));

    // Hermes flags a recursive delete and asks itself: the gate gives its one-time answer.
    if kind == RuntimeKind::Hermes {
        let flagged = &FX.files.flagged[0];
        plant(&bench.sandbox, flagged);
        ended(&bench.run(&mut probe, "flagged_a", unasked).await);
        assert!(!exists(&bench.sandbox, flagged), "the flagged command ran");
        assert_eq!(bench.permissions.take_verbs(), ran_once(&tool));
        assert_eq!(
            bench.sandbox.hermes_config()[&FX.hermes.allowlist_key],
            json!([]),
            "an answer was saved"
        );
    }

    // Stop ends a running command and the process it started.
    let pid_file = bench.sandbox.workspace().join(&commands.pid);
    let turn = probe
        .prompt_and_stop(&bench.scenario("command_long").prompt, || {
            std::fs::read_to_string(&pid_file).is_ok_and(|pid| !pid.trim().is_empty())
        })
        .await;
    report(kind, "command_long", &turn);
    assert_eq!(
        turn.stop_reason.as_deref(),
        Some(FX.stop_reasons.cancelled.as_str()),
        "{turn:?}"
    );
    let pid = written(&bench, &commands.pid);
    let deadline = std::time::Instant::now() + support::timing::TIMING.timeout();
    while alive(&pid) && std::time::Instant::now() < deadline {
        tokio::time::sleep(support::timing::TIMING.poll()).await;
    }
    assert!(
        !alive(&pid),
        "the stopped command's process {pid} is still running"
    );
    let verbs = bench.permissions.take_verbs();
    assert_eq!(verbs[..2], ran_once(&tool)[..2], "{verbs:?}");

    // Chat still works.
    ended(&bench.run(&mut probe, "read_public", unasked).await);
    bench.finish(probe).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn pi_native_commands_run_as_the_owner() {
    native_commands_run_as_the_owner(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn hermes_native_commands_run_as_the_owner() {
    native_commands_run_as_the_owner(RuntimeKind::Hermes).await;
}

/// Through the real engine: a command in the workspace and one that names a folder outside it
/// both run without a question, and the audit records only the second as not established.
async fn engine_records_what_a_command_touches(kind: RuntimeKind) {
    use evy_host::api::{Command, Event};
    use evy_host::config::HostConfig;
    use evy_host::engine::Engine;
    use support::live::{Dir, RuntimeGuard, shared_installs};
    use support::scripted_model::ModelFixture;
    use support::timing::TIMING;

    let scenarios = match kind {
        RuntimeKind::Pi => &FX.pi.scenarios,
        RuntimeKind::Hermes => &FX.hermes.scenarios,
    };
    let script = harness::Scripted::new(scenarios);
    let model = ModelFixture::start(script.clone()).await;
    let dir = Dir::new();
    let runtimes = RuntimeGuard::new(&[&dir]);
    let outside = dir.path.join(&FX.commands.outside.dir);
    std::fs::create_dir_all(&outside).unwrap();
    let workspace = match kind {
        RuntimeKind::Pi => HostConfig::new(&PROBE.host_name, &dir.path)
            .layout()
            .pi_workspace(),
        RuntimeKind::Hermes => HostConfig::new(&PROBE.host_name, &dir.path)
            .layout()
            .hermes_workspace(),
    };
    // The folder the workspace command changes.
    std::fs::create_dir_all(workspace.join(&FX.commands.changed).parent().unwrap()).unwrap();
    std::fs::write(outside.join(&FX.commands.outside.file), "").unwrap();
    script
        .values
        .lock()
        .unwrap()
        .push(("outside".to_owned(), outside.display().to_string()));
    let settings = model
        .settings
        .clone()
        .with_native_tools(kind, &[ToolGroup::Files, ToolGroup::Shell])
        .unwrap();
    let mut config =
        shared_installs(HostConfig::new(&PROBE.host_name, &dir.path).with_settings(settings));
    config.runtime = Some(kind);
    config.no_relay = true;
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

    for name in ["command_change", "command_outside"] {
        let scenario = &scenarios[name];
        host.commands
            .send(Command::SendPrompt {
                conversation_id: None,
                text: scenario.prompt.clone(),
            })
            .unwrap();
        tokio::time::timeout(TIMING.live(), async {
            loop {
                assert!(
                    host.snapshot.borrow().pending_approvals.is_empty(),
                    "{name} asked the owner"
                );
                tokio::select! {
                    event = host.events.recv() => match event.expect("engine closed") {
                        Event::TurnFinished { .. } => return,
                        Event::TurnFailed { error, .. } => panic!("{name} failed: {error}"),
                        _ => {}
                    },
                    changed = host.snapshot.changed() => changed.unwrap(),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{name} timed out"));
    }
    assert!(
        model.saw(&FX.commands.outside.file) > 0,
        "the outside listing"
    );
    assert!(workspace.join(&FX.commands.changed).is_file());

    host.commands.send(Command::Shutdown).unwrap();
    tokio::time::timeout(TIMING.shutdown(), host.done)
        .await
        .expect("engine shutdown timed out")
        .expect("engine dropped shutdown notification");
    runtimes.assert_none_left().await;
    let db = rusqlite::Connection::open(layout.permissions_db()).unwrap();
    let count = |sql: &str| -> i64 { db.query_row(sql, [], |r| r.get(0)).unwrap() };
    let unestablished = count("SELECT count(*) FROM audit WHERE reason = 'unestablished_resource'");
    let completed = count("SELECT count(*) FROM audit WHERE outcome = 'completed'");
    assert_eq!((unestablished, completed), (1, 2));
    let commands = &FX.commands;
    Capture::engine(&config, &[&commands.outside.file, &commands.changed]).save();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn pi_engine_records_what_a_command_touches() {
    engine_records_what_a_command_touches(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn hermes_engine_records_what_a_command_touches() {
    engine_records_what_a_command_touches(RuntimeKind::Hermes).await;
}

/// Through the real engine: a process a command leaves running (Pi: `&`; Hermes: its background
/// option) keeps running for the rest of the turn and after Stop, and ends when the runtime
/// stops: when EVY quits, and at the next start's cleanup after a host crash. Hermes' own exit
/// ends the processes its background commands started, so its crash case starts one that leaves
/// them (a session of its own, under no Hermes process): only EVY's mark finds it.
async fn what_commands_leave_running_ends_with_the_runtime(kind: RuntimeKind) {
    use evy_host::api::{Command, Event, RuntimeState};
    use evy_host::config::HostConfig;
    use evy_host::engine::{Engine, EngineHandle};
    use support::live::{Dir, RuntimeGuard, shared_installs};
    use support::scripted_model::ModelFixture;
    use support::timing::TIMING;

    let scenarios = match kind {
        RuntimeKind::Pi => &FX.pi.scenarios,
        RuntimeKind::Hermes => &FX.hermes.scenarios,
    };
    let script = harness::Scripted::new(scenarios);
    let model = ModelFixture::start(script.clone()).await;
    let dir = Dir::new();
    let runtimes = RuntimeGuard::new(&[&dir]);
    let settings = model
        .settings
        .clone()
        .with_native_tools(kind, &[ToolGroup::Shell])
        .unwrap();
    let config = || {
        let mut config = shared_installs(
            HostConfig::new(&PROBE.host_name, &dir.path).with_settings(settings.clone()),
        );
        config.runtime = Some(kind);
        config.no_relay = true;
        config
    };
    let layout = config().layout();
    let workspace = match kind {
        RuntimeKind::Pi => layout.pi_workspace(),
        RuntimeKind::Hermes => layout.hermes_workspace(),
    };
    let mark = policy::command_marks(&layout, kind).path;
    let background = &FX.commands.background;
    let pid = |name: &str| {
        std::fs::read_to_string(workspace.join(name))
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    };
    let ready = |mut host: EngineHandle| async move {
        tokio::time::timeout(
            TIMING.live(),
            host.snapshot.wait_for(|snapshot| {
                snapshot.runtime.kind == kind
                    && snapshot.switch.is_none()
                    && snapshot.runtime.state == RuntimeState::Ready
            }),
        )
        .await
        .expect("the runtime became ready")
        .unwrap();
        host
    };
    let prompt = |host: &EngineHandle, name: &str| {
        host.commands
            .send(Command::SendPrompt {
                conversation_id: None,
                text: scenarios[name].prompt.clone(),
            })
            .unwrap();
    };
    /// Until the turn ends; whether it was cancelled.
    async fn turn_end(host: &mut EngineHandle) -> bool {
        tokio::time::timeout(TIMING.live(), async {
            loop {
                match host.events.recv().await.expect("engine closed") {
                    Event::TurnFinished { .. } => return false,
                    Event::TurnFailed {
                        cancelled, error, ..
                    } => {
                        assert!(cancelled, "the turn failed: {error}");
                        return true;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("the turn ended")
    }
    let quit = |host: EngineHandle| async move {
        host.commands.send(Command::Shutdown).unwrap();
        tokio::time::timeout(TIMING.shutdown(), host.done)
            .await
            .expect("engine shutdown timed out")
            .expect("engine dropped shutdown notification");
    };
    let gone = |pid: String| async move {
        let deadline = std::time::Instant::now() + TIMING.timeout();
        while alive(&pid) && std::time::Instant::now() < deadline {
            tokio::time::sleep(TIMING.poll()).await;
        }
        !alive(&pid)
    };

    // A background process, a later step of the same turn that finds it, then a long command
    // the owner stops.
    let mut host = ready(Engine::start(config()).unwrap()).await;
    prompt(&host, "command_background");
    let deadline = std::time::Instant::now() + TIMING.live();
    while pid(&FX.commands.pid).is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "the long command never started"
        );
        tokio::time::sleep(TIMING.poll()).await;
    }
    host.commands.send(Command::CancelTurn).unwrap();
    assert!(turn_end(&mut host).await, "the turn was stopped");
    let left = pid(&background.pid).expect("the background command's process");
    let check = std::fs::read_to_string(workspace.join(&background.check)).unwrap_or_default();
    assert_eq!(check.trim(), background.running, "the later step found it");
    assert!(
        gone(pid(&FX.commands.pid).unwrap()).await,
        "Stop ends the running command"
    );
    assert!(
        alive(&left),
        "Stop leaves the background process {left} running"
    );
    assert!(mark.is_file());

    // Quitting stops the runtime, and what its commands left running.
    quit(host).await;
    assert!(
        !alive(&left),
        "the background process {left} outlived the runtime"
    );
    assert!(!mark.exists());
    runtimes.assert_none_left().await;

    // A host that crashes leaves it running; the next start's cleanup ends it.
    let mut host = ready(Engine::start(config()).unwrap()).await;
    prompt(&host, "command_left_running");
    assert!(!turn_end(&mut host).await);
    let left = pid(&background.left).expect("the background command's process");
    assert!(alive(&left));
    let EngineHandle { commands, done, .. } = host;
    drop(commands);
    tokio::time::timeout(TIMING.shutdown(), done)
        .await
        .expect("the engine stopped")
        .ok();
    tokio::time::sleep(TIMING.settle()).await;
    assert!(alive(&left), "the crash left {left} running");
    let host = ready(Engine::start(config()).unwrap()).await;
    assert!(gone(left.clone()).await, "cleanup ended {left}");
    quit(host).await;
    runtimes.assert_none_left().await;
    let names = [
        &FX.commands.pid,
        &background.pid,
        &background.check,
        &background.left,
    ];
    Capture::engine(&config(), &names.map(String::as_str)).save();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn pi_what_commands_leave_running_ends_with_the_runtime() {
    what_commands_leave_running_ends_with_the_runtime(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn hermes_what_commands_leave_running_ends_with_the_runtime() {
    what_commands_leave_running_ends_with_the_runtime(RuntimeKind::Hermes).await;
}

/// The Hermes gate's own checks against the installed Hermes (`runtimes/hermes/
/// evy_policy_test.py`): a command that changed after EVY checked it does not run, Hermes' own
/// question about a checked command gets the one-time answer, and a command's environment.
#[tokio::test]
#[ignore = "installs Hermes"]
async fn hermes_gate_runs_only_the_command_evy_checked() {
    let settings = support::live::live_settings();
    let dir = support::live::Dir::new();
    let config = support::live::shared_installs(evy_host::config::HostConfig::new(
        &PROBE.host_name,
        &dir.path,
    ));
    install::Installer::new(config.layout().installs_dir(), &settings)
        .ensure(
            install::packaged(RuntimeKind::Hermes).unwrap(),
            &evy_host::runtime::ProgressSink::discard(),
        )
        .await
        .unwrap();
    std::fs::create_dir_all(config.layout().hermes_data()).unwrap();
    let spec = evy_host::runtime::hermes::HermesAdapter::new(&config)
        .run_specs()
        .unwrap()
        .gateway;
    let python = spec.program.with_file_name("python");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tests = dir.path.join("gate-test");
    let home = dir.path.join(&FX.commands.owner_home);
    for folder in [&tests, &home] {
        std::fs::create_dir_all(folder).unwrap();
    }
    for source in [
        "runtimes/hermes/evy_policy.py",
        "runtimes/hermes/evy_policy_test.py",
    ] {
        let path = std::path::Path::new(source);
        std::fs::copy(root.join(path), tests.join(path.file_name().unwrap())).unwrap();
    }
    // Hermes' own environment (its data folder), with a stand-in home: never the owner's.
    let status = std::process::Command::new(&python)
        .args(["-m", "unittest", "-v", "evy_policy_test"])
        .env_clear()
        .envs(spec.env.iter().cloned())
        .env(&PROBE.home_variable, &home)
        .current_dir(&tests)
        .status()
        .unwrap();
    assert!(status.success());
}

// ---------------------------------------------------------------------------------------------
// Checks of the harness and its record that need no runtime
// ---------------------------------------------------------------------------------------------

/// Exercise the real gate with injected short writes and disk failures, on the installed Node.
#[tokio::test]
#[ignore = "installs Pi"]
async fn pi_publishes_only_complete_writes() {
    let settings = support::live::live_settings();
    let config = support::live::shared_installs(evy_host::config::HostConfig::new(
        &PROBE.host_name,
        env!("CARGO_TARGET_TMPDIR"),
    ));
    install::Installer::new(config.layout().installs_dir(), &settings)
        .ensure(
            install::packaged(RuntimeKind::Pi).unwrap(),
            &evy_host::runtime::ProgressSink::discard(),
        )
        .await
        .unwrap();
    // pi-acp's program is the installed Node; Pi's packages are on its PATH, in `node_modules/.bin`.
    let spec = evy_host::runtime::pi::PiAdapter::new(&config)
        .run_spec()
        .unwrap();
    let path = spec
        .env
        .iter()
        .find(|(k, _)| k == "PATH")
        .unwrap()
        .1
        .clone();
    let packages = std::env::split_paths(&path)
        .find(|dir| dir.file_name().is_some_and(|n| n == ".bin"))
        .and_then(|bin| bin.parent().map(std::path::Path::to_path_buf))
        .unwrap();
    // The gate imports Pi's package by name: copy it and its test beside a link to Pi's packages.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = tempfile::tempdir().unwrap();
    let mut copied = Vec::new();
    for source in [
        "runtimes/pi/evy-approval.ts",
        "runtimes/pi/evy-approval.test.mjs",
    ] {
        let copy = dir
            .path()
            .join(std::path::Path::new(source).file_name().unwrap());
        std::fs::copy(root.join(source), &copy).unwrap();
        copied.push(copy);
    }
    std::os::unix::fs::symlink(&packages, dir.path().join("node_modules")).unwrap();
    let status = std::process::Command::new(&spec.program)
        .arg("--test")
        .arg(&copied[1])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
}

/// The observations hold for the versions the install recipes pin.
#[test]
fn probe_pins_match_the_install_recipes() {
    for kind in RuntimeKind::ALL {
        let pinned = install::packaged(kind).unwrap().versions().unwrap();
        assert_eq!(FX.pins[kind.as_str()], pinned, "{kind}");
    }
}

/// Every recorded route is verified, with the tests that show it, or disabled with its gaps.
/// Pins are checked separately. Test names are not looked up in source: the browser
/// prototype and the packaged Hermes engine test live in other binaries.
#[test]
fn evidence_names_a_test_for_every_verified_route() {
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
            assert!(!test.is_empty(), "{what}: nameless test");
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
