//! The Tools panel: what each tool's row says and offers, and what its buttons send.

use evy_contracts::accounts::{GoogleAccount, GoogleAccounts};
use evy_contracts::installs::{Source, ToolAction, ToolActivity, ToolView, UpdateState};
use evy_desktop::settings::{AppAction, desktop};
use evy_host::api::{Command, Event, HostSnapshot};
use evy_host::fresh::now_ms;
use gpui::{TestAppContext, VisualTestContext};
use gpui_kit::test::TestWindowExt as _;

use crate::fixture::FX;
use crate::harness::{
    binding, click, disabled, drag_divider, element_bounds, has, label, open_app, ready_snapshot,
};

const REASON: &str = "EVY cannot update /opt/pi";
const BUTTONS: [&str; 5] = [
    "install",
    "update",
    "remove",
    "confirm-remove",
    "cancel-remove",
];

/// Pi, found and up to date.
fn pi() -> ToolView {
    ToolView {
        tool: "pi".into(),
        label: "Pi".into(),
        purposes: vec!["agent_runtime"],
        program: Some("/opt/pi".into()),
        version: Some("1.8.0".into()),
        source: Some(Source::Found),
        latest: Some("1.8.0".into()),
        checked_at_ms: None,
        update: UpdateState::UpToDate,
        activity: ToolActivity::Idle,
        failure: None,
        actions: Vec::new(),
    }
}

fn outdated() -> ToolView {
    ToolView {
        latest: Some("1.9.0".into()),
        update: UpdateState::Available,
        actions: vec![ToolAction::Update],
        ..pi()
    }
}

fn missing() -> ToolView {
    ToolView {
        program: None,
        version: None,
        source: None,
        update: UpdateState::Unknown,
        actions: vec![ToolAction::Install],
        ..pi()
    }
}

/// EVY's own copy, which it does not use, with a newer version.
fn removable() -> ToolView {
    ToolView {
        source: Some(Source::InstalledByEvy),
        actions: vec![ToolAction::Update, ToolAction::Remove],
        ..outdated()
    }
}

fn busy(activity: ToolActivity) -> ToolView {
    ToolView {
        activity,
        actions: Vec::new(),
        ..removable()
    }
}

fn change(tool: &str, action: ToolAction) -> Command {
    let tool = tool.to_owned();
    Command::ChangeTool { tool, action }
}

fn with(tools: Vec<ToolView>) -> HostSnapshot {
    let mut snapshot = ready_snapshot();
    snapshot.tools = tools;
    snapshot
}

fn toggle(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(binding(desktop(), AppAction::ToggleToolsPanel));
}

/// The kinds of button the row of `tool` has.
fn buttons(cx: &mut VisualTestContext, tool: &str) -> Vec<&'static str> {
    let shown = |kind: &&str| has(cx, &format!("{kind}-tool-{tool}"));
    BUTTONS.into_iter().filter(shown).collect()
}

fn says(cx: &mut VisualTestContext, part: &str) -> Option<String> {
    let id = format!("tool-pi-{part}");
    has(cx, &id).then(|| label(cx, &id).unwrap())
}

#[gpui::test]
fn the_shortcut_and_the_sidebar_toggle_the_panel_in_the_place_of_the_debug_panel(
    cx: &mut TestAppContext,
) {
    let (app, cx, _fx) = open_app(cx, with(vec![pi()]));
    assert!(!has(cx, "tools-panel"));
    toggle(cx);
    assert!(app.read_with(cx, |a, _| a.tools_open()) && has(cx, "tools-panel"));
    toggle(cx);
    assert!(!app.read_with(cx, |a, _| a.tools_open()) && !has(cx, "tools-panel"));

    cx.simulate_keystrokes(binding(desktop(), AppAction::ToggleDebugPanel));
    assert!(has(cx, "debug-panel"));
    click(cx, "toggle-tools");
    assert!(has(cx, "tools-panel") && !has(cx, "debug-panel"));
    assert!(!app.read_with(cx, |a, _| a.debug_open()));
    cx.simulate_keystrokes(binding(desktop(), AppAction::ToggleDebugPanel));
    assert!(has(cx, "debug-panel") && !has(cx, "tools-panel"));
    assert!(!app.read_with(cx, |a, _| a.tools_open()));
}

#[gpui::test]
fn the_divider_resizes_the_panel_and_the_debug_panel_keeps_its_width(cx: &mut TestAppContext) {
    let (_app, cx, _fx) = open_app(cx, with(vec![pi()]));
    toggle(cx);
    let start = element_bounds(cx, "tools-panel").size.width;
    assert!((start.as_f32() - desktop().layout.tools_panel.width).abs() < 1.);
    let viewport = cx.update(|window, _| window.viewport_size().width.as_f32());
    drag_divider(cx, "tools-divider", viewport - start.as_f32() - 60.);
    let wider = element_bounds(cx, "tools-panel").size.width;
    assert!((wider - start).as_f32() > 50., "{start:?} -> {wider:?}");
    cx.simulate_keystrokes(binding(desktop(), AppAction::ToggleDebugPanel));
    let debug = element_bounds(cx, "debug-panel").size.width.as_f32();
    assert!((debug - desktop().layout.debug_panel.width).abs() < 1.);
}

#[gpui::test]
fn each_state_has_its_status_and_exactly_its_buttons(cx: &mut TestAppContext) {
    let step = || "downloading".to_owned();
    let not_by_evy = ToolView {
        update: UpdateState::NotByEvy {
            reason: REASON.into(),
        },
        actions: Vec::new(),
        ..outdated()
    };
    let unknown = ToolView {
        latest: None,
        update: UpdateState::Unknown,
        ..pi()
    };
    let cases: Vec<(ToolView, Option<&str>, &[&str])> = vec![
        (pi(), Some("Up to date"), &[]),
        (outdated(), Some("Update available: 1.9.0"), &["update"]),
        (
            not_by_evy,
            Some("Update available: 1.9.0. EVY cannot update /opt/pi."),
            &[],
        ),
        (
            unknown,
            Some("EVY does not know yet if there is a newer version"),
            &[],
        ),
        (missing(), None, &["install"]),
        (
            removable(),
            Some("Update available: 1.9.0"),
            &["update", "remove"],
        ),
        (
            busy(ToolActivity::Waiting),
            Some("Waiting for EVY to finish something else"),
            &[],
        ),
        (busy(ToolActivity::Checking), Some("Checking"), &[]),
        (
            busy(ToolActivity::Installing { step: step() }),
            Some("Installing: downloading"),
            &[],
        ),
        (
            busy(ToolActivity::Updating { step: step() }),
            Some("Updating: downloading"),
            &[],
        ),
        (
            busy(ToolActivity::GoingBack { step: step() }),
            Some("Going back: downloading"),
            &[],
        ),
        (busy(ToolActivity::Removing), Some("Removing"), &[]),
    ];
    let (_app, cx, fx) = open_app(cx, with(Vec::new()));
    toggle(cx);
    for (tool, status, offered) in cases {
        let shown = format!("{tool:?}");
        fx.set_snapshot(|s| s.tools = vec![tool]);
        cx.run_until_parked();
        assert_eq!(says(cx, "status").as_deref(), status, "{shown}");
        assert_eq!(buttons(cx, "pi"), offered, "{shown}");
    }
}

#[gpui::test]
fn a_row_says_what_the_tool_is_for_where_it_is_from_and_what_failed(cx: &mut TestAppContext) {
    let (_app, cx, fx) = open_app(cx, with(vec![pi()]));
    toggle(cx);
    let used_for = "Answers your messages and does the work you ask for";
    assert_eq!(says(cx, "label").as_deref(), Some("Pi"));
    assert_eq!(says(cx, "purpose").as_deref(), Some(used_for));
    assert_eq!(says(cx, "version").as_deref(), Some("Version 1.8.0"));
    assert_eq!(
        says(cx, "source").as_deref(),
        Some("Found on this computer")
    );
    assert_eq!(says(cx, "failure"), None);

    fx.set_snapshot(|s| {
        s.tools = vec![ToolView {
            label: "browser support".into(),
            purposes: Vec::new(),
            failure: Some("Pi could not be updated.".into()),
            ..removable()
        }];
    });
    cx.run_until_parked();
    assert_eq!(says(cx, "label").as_deref(), Some("Browser support"));
    assert_eq!(
        says(cx, "purpose").as_deref(),
        Some("Another tool needs it")
    );
    assert_eq!(says(cx, "source").as_deref(), Some("Installed by EVY"));
    assert_eq!(
        says(cx, "failure").as_deref(),
        Some("Pi could not be updated.")
    );

    fx.set_snapshot(|s| s.tools = vec![missing()]);
    cx.run_until_parked();
    assert_eq!(says(cx, "source").as_deref(), Some("Not installed"));
    assert_eq!(says(cx, "version"), None);

    let not_looked_at_yet = ToolView {
        activity: ToolActivity::Checking,
        ..missing()
    };
    fx.set_snapshot(|s| s.tools = vec![not_looked_at_yet]);
    cx.run_until_parked();
    assert_eq!(says(cx, "source"), None);
}

#[gpui::test]
fn the_header_checks_and_says_when_the_newest_check_was(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, with(vec![pi()]));
    toggle(cx);
    assert_eq!(
        label(cx, "tools-checked").as_deref(),
        Some("Not checked yet")
    );
    click(cx, "check-tools");
    assert_eq!(fx.commands(), vec![Command::CheckTools]);

    fx.set_snapshot(|s| {
        let checked = |hours: i64| ToolView {
            checked_at_ms: Some(now_ms() - hours * 3_600_000 - 60_000),
            ..pi()
        };
        let node = ToolView {
            tool: "node".into(),
            ..checked(3)
        };
        s.tools = vec![checked(5), node];
    });
    cx.run_until_parked();
    assert_eq!(
        label(cx, "tools-checked").as_deref(),
        Some("Last checked 3h ago")
    );
    assert!(!disabled(cx, "check-tools"));
    fx.set_snapshot(|s| s.tools = vec![busy(ToolActivity::Checking)]);
    cx.run_until_parked();
    assert!(disabled(cx, "check-tools"));
}

#[gpui::test]
fn install_and_update_send_their_command_at_once(cx: &mut TestAppContext) {
    let hermes = ToolView {
        tool: "hermes".into(),
        ..missing()
    };
    let (_app, cx, mut fx) = open_app(cx, with(vec![outdated(), hermes]));
    toggle(cx);
    click(cx, "update-tool-pi");
    assert_eq!(fx.commands(), vec![change("pi", ToolAction::Update)]);
    click(cx, "install-tool-hermes");
    assert_eq!(fx.commands(), vec![change("hermes", ToolAction::Install)]);
}

#[gpui::test]
fn a_tool_is_removed_only_once_i_confirm(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, with(vec![removable()]));
    let asks = ["confirm-remove", "cancel-remove"];
    toggle(cx);
    click(cx, "remove-tool-pi");
    assert_eq!(buttons(cx, "pi"), asks);
    click(cx, "cancel-remove-tool-pi");
    assert_eq!(buttons(cx, "pi"), ["update", "remove"]);

    // A question left open is not there when the panel opens again.
    click(cx, "remove-tool-pi");
    toggle(cx);
    toggle(cx);
    assert_eq!(buttons(cx, "pi"), ["update", "remove"]);

    // Nor after the host stopped offering the removal.
    click(cx, "remove-tool-pi");
    fx.set_snapshot(|s| s.tools = vec![busy(ToolActivity::Waiting)]);
    cx.run_until_parked();
    assert_eq!(buttons(cx, "pi"), <[&str; 0]>::default());
    fx.set_snapshot(|s| s.tools = vec![removable()]);
    cx.run_until_parked();
    assert_eq!(buttons(cx, "pi"), ["update", "remove"]);

    // The confirmation takes the place of a Remove without an Update before it.
    fx.set_snapshot(|s| s.tools[0].actions = vec![ToolAction::Remove]);
    cx.run_until_parked();
    cx.update(|window, cx| window.double_click("remove-tool-pi", cx));
    cx.run_until_parked();
    assert_eq!(buttons(cx, "pi"), asks);
    assert_eq!(fx.commands(), Vec::new());
    click(cx, "confirm-remove-tool-pi");
    assert_eq!(fx.commands(), vec![change("pi", ToolAction::Remove)]);
    assert_eq!(buttons(cx, "pi"), ["remove"]);
}

#[gpui::test]
fn the_panel_says_when_no_engine_takes_its_command(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, with(vec![pi()]));
    toggle(cx);
    fx.commands = tokio::sync::mpsc::unbounded_channel().1;
    assert!(!has(cx, "tools-engine-gone"));
    click(cx, "check-tools");
    assert!(has(cx, "tools-engine-gone"));
}

const HOME: &str = "home@example.com";
const WORK: &str = "work@example.com";

fn google(emails: &[&str]) -> GoogleAccounts {
    let accounts = emails.iter().map(|email| GoogleAccount {
        email: (*email).into(),
        signed_out: false,
    });
    GoogleAccounts {
        set_up: true,
        accounts: accounts.collect(),
        ..GoogleAccounts::default()
    }
}

#[gpui::test]
fn an_account_is_connected_on_googles_page_and_the_panel_says_how_it_went(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, with(vec![pi()]));
    toggle(cx);
    // This copy of EVY has no Google client.
    assert!(
        label(cx, "google-purpose")
            .unwrap()
            .contains("no Google client")
    );
    assert!(!has(cx, "connect-google"));

    fx.set_snapshot(|s| s.google = google(&[]));
    cx.run_until_parked();
    assert!(!has(cx, "google-signing-in") && !has(cx, "google-failure"));
    click(cx, "connect-google");
    assert_eq!(fx.commands(), vec![Command::ConnectGoogle]);
    let page = FX.sign_in_page.as_str();
    fx.send(Event::OpenPage(page.parse().unwrap()));
    cx.run_until_parked();
    assert_eq!(cx.opened_url().as_deref(), Some(page));

    fx.set_snapshot(|s| s.google.signing_in = true);
    cx.run_until_parked();
    assert!(has(cx, "google-signing-in"));
    // I closed the page, and ask for it again.
    click(cx, "connect-google");
    assert_eq!(fx.commands(), vec![Command::ConnectGoogle]);

    fx.set_snapshot(|s| {
        s.google = GoogleAccounts {
            failure: Some("Google said no.".into()),
            ..google(&[HOME, WORK])
        };
        s.google.accounts[1].signed_out = true;
    });
    cx.run_until_parked();
    assert_eq!(
        label(cx, "google-failure").as_deref(),
        Some("Google said no.")
    );
    assert!(has(cx, &format!("email-account-{HOME}")));
    assert!(!has(cx, &format!("signed-out-account-{HOME}")));
    assert!(has(cx, &format!("signed-out-account-{WORK}")));
}

#[gpui::test]
fn an_account_is_removed_only_once_i_confirm(cx: &mut TestAppContext) {
    let mut snapshot = with(vec![removable()]);
    snapshot.google = google(&[HOME, WORK]);
    let (_app, cx, mut fx) = open_app(cx, snapshot);
    let button = |kind: &str, email: &str| format!("{kind}-account-{email}");
    toggle(cx);
    click(cx, &button("remove", HOME));
    assert!(!has(cx, &button("confirm-remove", WORK)));
    click(cx, &button("cancel-remove", HOME));
    assert!(!has(cx, &button("confirm-remove", HOME)));

    // One question at a time: a tool's takes the place of an account's.
    click(cx, &button("remove", HOME));
    click(cx, "remove-tool-pi");
    assert!(!has(cx, &button("confirm-remove", HOME)));
    assert!(has(cx, "confirm-remove-tool-pi"));
    assert_eq!(fx.commands(), Vec::new());

    click(cx, &button("remove", WORK));
    click(cx, &button("confirm-remove", WORK));
    let removed = Command::DisconnectGoogle { email: WORK.into() };
    assert_eq!(fx.commands(), vec![removed]);

    // A question about an account that is gone goes with it.
    click(cx, &button("remove", HOME));
    fx.set_snapshot(|s| s.google = google(&[WORK]));
    cx.run_until_parked();
    fx.set_snapshot(|s| s.google = google(&[HOME, WORK]));
    cx.run_until_parked();
    assert!(!has(cx, &button("confirm-remove", HOME)));
}
