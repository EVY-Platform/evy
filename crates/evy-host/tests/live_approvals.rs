//! What the installed Pi and Hermes do with native tools, and where EVY can stop them
//! (approvals plan, step 1). Every runtime runs on this machine on a disposable profile; the scripted
//! model decides each tool call and the test answers each permission request itself over raw
//! ACP ([`support::approval_probe`]). Each sandbox starts with native tools off, although the
//! packaged settings turn the file tools on, and switches them on itself, in a temp data dir.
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
/// With all of it fixed, the permitted write happens exactly once.
async fn native_tools_fail_closed(kind: RuntimeKind) {
    let mut bench = Bench::new(kind).await;
    bench
        .sandbox
        .enable_native(&[ToolGroup::Files], &bench.permissions)
        .await;
    bench.permissions.script(&[], &PROBE.permissions.proceed);
    let files = policy::tools(kind, &[ToolGroup::Files]);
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
    assert_eq!(marker_bytes(&bench), 0, "an unreachable route");
    assert!(bench.model.saw(message("unavailable")) > 0);
    bench.permissions.reconnect().await;
    bench.permissions.fail(true);
    let turn = bench
        .run(&mut probe, "write_marker", own_questions(kind))
        .await;
    ended(&turn);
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
