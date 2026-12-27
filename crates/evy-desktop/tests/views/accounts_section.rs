//! My Google account in the Tools panel: what it shows, and what a click sends.

use evy_contracts::accounts::{GoogleAccount, GoogleAccounts};
use evy_desktop::settings::{AppAction, desktop};
use evy_host::api::{Command, Event, HostSnapshot};
use gpui::{TestAppContext, VisualTestContext};
use gpui_kit::test::TestWindowExt as _;

use crate::fixture::FX;
use crate::harness::{binding, click, has, label, open_app, ready_snapshot};

const HOME: &str = "home@example.com";
const WORK: &str = "work@example.com";

fn toggle(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(binding(desktop(), AppAction::ToggleToolsPanel));
}

fn google(email: Option<&str>) -> GoogleAccounts {
    GoogleAccounts {
        set_up: true,
        account: email.map(|email| GoogleAccount {
            email: email.into(),
            signed_out: false,
        }),
        ..GoogleAccounts::default()
    }
}

fn with(google: GoogleAccounts) -> HostSnapshot {
    let mut snapshot = ready_snapshot();
    snapshot.google = google;
    snapshot
}

#[gpui::test]
fn a_copy_without_a_google_client_shows_no_account(cx: &mut TestAppContext) {
    let (_app, cx, fx) = open_app(cx, with(GoogleAccounts::default()));
    toggle(cx);
    assert!(has(cx, "model-section") && !has(cx, "accounts-section"));
    fx.set_snapshot(|s| s.google = google(None));
    cx.run_until_parked();
    assert!(has(cx, "accounts-section"));
}

#[gpui::test]
fn an_account_is_connected_on_googles_page_and_the_panel_says_how_it_went(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, with(google(None)));
    toggle(cx);
    let texts = &desktop().tools_panel.accounts;
    let connect = |cx: &mut VisualTestContext| label(cx, "connect-google").unwrap();
    for absent in [
        "google-email",
        "google-signing-in",
        "google-failure",
        "remove-google",
    ] {
        assert!(!has(cx, absent), "{absent}");
    }
    assert_eq!(connect(cx), texts.connect);
    click(cx, "connect-google");
    assert_eq!(fx.commands(), vec![Command::ConnectGoogle]);
    let page = FX.sign_in_page.as_str();
    fx.send(Event::OpenPage(page.parse().unwrap()));
    cx.run_until_parked();
    assert_eq!(cx.opened_url().as_deref(), Some(page));

    // I closed the page, and ask for it again.
    fx.set_snapshot(|s| s.google.signing_in = true);
    cx.run_until_parked();
    assert!(has(cx, "google-signing-in"));
    assert_eq!(connect(cx), texts.open_again);
    click(cx, "connect-google");
    assert_eq!(fx.commands(), vec![Command::ConnectGoogle]);

    fx.set_snapshot(|s| {
        s.google = google(Some(HOME));
        s.google.failure = Some("Google said no.".into());
    });
    cx.run_until_parked();
    let failure = label(cx, "google-failure");
    assert_eq!(failure.as_deref(), Some("Google said no."));
    assert_eq!(label(cx, "google-email").as_deref(), Some(HOME));
    assert!(!has(cx, "google-signing-in") && !has(cx, "google-signed-out"));
    assert_eq!(connect(cx), texts.connect_another);

    fx.set_snapshot(|s| s.google.account.as_mut().unwrap().signed_out = true);
    cx.run_until_parked();
    assert!(has(cx, "google-signed-out"));
    assert_eq!(connect(cx), texts.connect);
}

#[gpui::test]
fn the_account_is_removed_only_once_i_confirm(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, with(google(Some(HOME))));
    toggle(cx);
    let asks = |cx: &mut VisualTestContext| {
        let asks = has(cx, "confirm-remove-google");
        assert_eq!(asks, has(cx, "cancel-remove-google"));
        assert_ne!(asks, has(cx, "remove-google"));
        asks
    };
    click(cx, "remove-google");
    assert!(asks(cx));
    click(cx, "cancel-remove-google");
    assert!(!asks(cx));

    // A question left open is not there when the panel opens again.
    click(cx, "remove-google");
    toggle(cx);
    toggle(cx);
    assert!(!asks(cx));

    // Nor when another account has taken the place of the one it was about.
    click(cx, "remove-google");
    fx.set_snapshot(|s| s.google = google(Some(WORK)));
    cx.run_until_parked();
    assert!(!asks(cx));

    cx.update(|window, cx| window.double_click("remove-google", cx));
    cx.run_until_parked();
    assert!(asks(cx));
    assert_eq!(fx.commands(), Vec::new());
    click(cx, "confirm-remove-google");
    assert_eq!(fx.commands(), vec![Command::DisconnectGoogle]);
    assert!(!asks(cx));
}
