//! The window before EVY has started: the box, what stopped the start, and the way into the app.

use std::path::Path;

use evy_desktop::settings::desktop;
use evy_desktop::start_view::{StartView, StarterEnds};
use evy_host::api::{StartFailure, StartPart, StartRequest};
use evy_host::engine::EngineHandle;
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use gpui_kit::component::Root;
use tokio::sync::mpsc;

use crate::harness::{
    Harness, click, composer_text, disabled, fake_engine, has, label, ready_snapshot,
};

/// The starter's side of the window.
struct Starter {
    requests: mpsc::UnboundedReceiver<StartRequest>,
    results: mpsc::UnboundedSender<Result<EngineHandle, StartFailure>>,
}

impl Starter {
    fn asked(&mut self) -> Vec<StartRequest> {
        std::iter::from_fn(|| self.requests.try_recv().ok()).collect()
    }

    fn fail(&self, cx: &mut VisualTestContext, failure: StartFailure) {
        self.results.send(Err(failure)).unwrap();
        cx.run_until_parked();
    }

    fn start(&self, cx: &mut VisualTestContext) -> Harness {
        let (handle, engine) = fake_engine(cx, ready_snapshot());
        self.results.send(Ok(handle)).unwrap();
        cx.run_until_parked();
        engine
    }
}

fn open(cx: &mut TestAppContext) -> (Entity<StartView>, &mut VisualTestContext, Starter) {
    cx.update(evy_desktop::init);
    let (requests, asked) = mpsc::unbounded_channel();
    let (tell, results) = mpsc::unbounded_channel();
    let ends = StarterEnds { requests, results };
    let mut view = None;
    let (_root, cx) = cx.add_window_view(|window, cx| {
        let start = cx.new(|cx| StartView::new(ends, window, cx));
        view = Some(start.clone());
        Root::new(start, window, cx)
    });
    cx.run_until_parked();
    let mut starter = Starter {
        requests: asked,
        results: tell,
    };
    assert_eq!(starter.asked(), [StartRequest::Start]);
    (view.unwrap(), cx, starter)
}

const FILE: &str = "/data/store";
const ERROR: &str = "opening it: not a database";

fn failure(part: StartPart) -> StartFailure {
    StartFailure::at(part, Path::new(FILE), &anyhow::anyhow!(ERROR))
}

fn typed(view: &Entity<StartView>, cx: &mut VisualTestContext) -> String {
    view.read_with(cx, |view, cx| view.composer().read(cx).value().to_string())
}

#[gpui::test]
fn the_box_takes_text_before_the_engine_exists(cx: &mut TestAppContext) {
    let (view, cx, mut starter) = open(cx);
    cx.simulate_input("Book the ferry");
    cx.simulate_keystrokes("enter");
    assert_eq!(typed(&view, cx), "Book the ferry");
    assert!(disabled(cx, "send"));
    let texts = &desktop().start;
    assert_eq!(label(cx, "composer-hint"), Some(texts.opening.clone()));
    assert!(!has(cx, "start-failure"));
    assert!(starter.asked().is_empty());
}

#[gpui::test]
fn a_start_failure_shows_one_message_and_try_again(cx: &mut TestAppContext) {
    let (view, cx, mut starter) = open(cx);
    cx.simulate_input("Book the ferry");
    let texts = &desktop().start;
    for part in [
        StartPart::Settings,
        StartPart::DataFolder,
        StartPart::InUse,
        StartPart::ChatStore,
        StartPart::PermissionStore,
        StartPart::Sync,
        StartPart::Host,
    ] {
        starter.fail(cx, failure(part));
        let title = texts.titles.of(part);
        assert_eq!(label(cx, "start-title").as_deref(), Some(title));
        // The second line leads to what is wrong: the file, or the error when there is none.
        let shown = match part {
            StartPart::InUse => None,
            StartPart::DataFolder => Some(texts.folder.replace("{path}", FILE)),
            StartPart::ChatStore | StartPart::PermissionStore => {
                Some(texts.file.replace("{path}", FILE))
            }
            _ => Some(ERROR.to_owned()),
        };
        assert_eq!(has(cx, "start-detail"), shown.is_some(), "{part:?}");
        if shown.is_some() {
            assert_eq!(label(cx, "start-detail"), shown, "{part:?}");
        }
        assert_eq!(label(cx, "composer-hint"), Some(texts.not_started.clone()));
        assert!(disabled(cx, "send"));

        click(cx, "start-try-again");
        assert_eq!(starter.asked(), [StartRequest::Start]);
        assert!(!has(cx, "start-failure"), "a new try is under way");
        assert_eq!(typed(&view, cx), "Book the ferry");
    }
}

#[gpui::test]
fn copy_the_details_copies_the_part_the_path_and_the_error(cx: &mut TestAppContext) {
    let (_view, cx, starter) = open(cx);
    starter.fail(cx, failure(StartPart::ChatStore));
    click(cx, "start-copy");
    let copied = cx.read_from_clipboard().unwrap().text().unwrap();
    for part in ["ChatStore", FILE, ERROR] {
        assert!(copied.contains(part), "{copied}");
    }
    let done = desktop().start.actions.copied.clone();
    assert_eq!(label(cx, "start-copy"), Some(done));

    // Another EVY is no fault to report.
    starter.fail(cx, failure(StartPart::InUse));
    assert!(!has(cx, "start-copy"));
}

#[gpui::test]
fn the_text_in_the_box_moves_into_the_conversation_view(cx: &mut TestAppContext) {
    let (view, cx, starter) = open(cx);
    cx.simulate_input("Book the ferry");
    let mut engine = starter.start(cx);
    let app = view.read_with(cx, |view, _| view.app().cloned()).unwrap();
    assert_eq!(composer_text(&app, cx), "Book the ferry");
    cx.simulate_keystrokes("enter");
    assert_eq!(engine.sent_in_new_chat(), ["Book the ferry"]);
}

#[gpui::test]
fn a_store_that_fails_while_running_shows_the_start_screen(cx: &mut TestAppContext) {
    let (view, cx, mut starter) = open(cx);
    let _engine = starter.start(cx);
    cx.simulate_input("Not sent yet");
    starter.fail(cx, failure(StartPart::PermissionStore));
    assert!(view.read_with(cx, |view, _| view.app().is_none()));
    assert!(has(cx, "start-failure"));
    assert_eq!(typed(&view, cx), "Not sent yet");

    click(cx, "start-try-again");
    assert_eq!(starter.asked(), [StartRequest::Start]);
    let _engine = starter.start(cx);
    let app = view.read_with(cx, |view, _| view.app().cloned()).unwrap();
    assert_eq!(composer_text(&app, cx), "Not sent yet");
}
