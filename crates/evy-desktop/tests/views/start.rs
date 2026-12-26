//! The window before EVY has started: the box, what stopped the start, and the way into the app.

use std::path::Path;

use evy_contracts::runtime_names::RuntimeKind;
use evy_desktop::actions::Quit;
use evy_desktop::app_view::ShutdownState;
use evy_desktop::settings::desktop;
use evy_desktop::start_view::{StartView, StarterEnds};
use evy_host::api::{
    Command, Draft, Event, PromptRefusal, StartCause, StartFailure, StartPart, StartRequest,
    StoreName, WaitingPrompt,
};
use evy_host::engine::EngineHandle;
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use gpui_kit::component::Root;
use tokio::sync::{mpsc, watch};

use crate::fixture::me;
use crate::harness::{
    Harness, add_conversation, click, composer_text, disabled, fake_engine, has, label,
    open_conversation, ready_snapshot,
};

/// The starter's side of the window.
struct Starter {
    requests: mpsc::UnboundedReceiver<StartRequest>,
    results: mpsc::UnboundedSender<Result<EngineHandle, StartFailure>>,
    drafts: watch::Sender<Vec<Draft>>,
}

impl Starter {
    /// What was asked since the last call, but for the drafts.
    fn asked(&mut self) -> Vec<StartRequest> {
        self.save_drafts().0
    }

    /// Saves the drafts of the requests as the real starter does. Returns the other requests, and
    /// what is saved.
    fn save_drafts(&mut self) -> (Vec<StartRequest>, Vec<Draft>) {
        let mut others = Vec::new();
        while let Ok(request) = self.requests.try_recv() {
            let StartRequest::SaveDraft(draft) = request else {
                others.push(request);
                continue;
            };
            self.drafts.send_modify(|saved| {
                saved.retain(|other| !other.same_place(&draft));
                if !draft.text.is_empty() {
                    saved.push(draft);
                }
            });
        }
        (others, self.drafts.borrow().clone())
    }

    /// The data folder opened, with what the last run left in it.
    fn open_folder(&self, cx: &mut VisualTestContext, left: Vec<Draft>) {
        self.drafts.send_replace(left);
        cx.run_until_parked();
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
    let (drafts, saved) = watch::channel(Vec::new());
    let ends = StarterEnds {
        requests,
        results,
        drafts: saved,
    };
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
        drafts,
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
    let titles = &texts.titles;
    for (part, title) in [
        (StartPart::Settings, &titles.settings),
        (StartPart::DataFolder, &titles.data_folder),
        (StartPart::InUse, &titles.in_use),
        (StartPart::ChatStore, &titles.chat_store),
        (StartPart::PermissionStore, &titles.permission_store),
        (StartPart::Sync, &titles.sync),
        (StartPart::Host, &titles.host),
    ] {
        starter.fail(cx, failure(part));
        assert_eq!(label(cx, "start-title").as_ref(), Some(title), "{part:?}");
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
        let unsaved = [StartPart::Settings, StartPart::DataFolder, StartPart::InUse];
        let hint = if unsaved.contains(&part) {
            &texts.not_saved
        } else {
            &texts.not_started
        };
        assert_eq!(label(cx, "composer-hint").as_ref(), Some(hint));
        assert!(disabled(cx, "send"));

        click(cx, "start-try-again");
        assert_eq!(starter.asked(), [StartRequest::Start]);
        assert!(!has(cx, "start-failure"), "a new try is under way");
        assert_eq!(typed(&view, cx), "Book the ferry");
    }
}

/// Each store that does not open offers to start without it, asks once more, and says what I lose.
#[gpui::test]
fn each_store_has_its_own_start_fresh_button(cx: &mut TestAppContext) {
    let (_view, cx, mut starter) = open(cx);
    let texts = &desktop().start;
    let (titles, fresh) = (&texts.titles, &texts.fresh);
    for (part, store, title, fresh) in [
        (
            StartPart::ChatStore,
            StoreName::Chat,
            &titles.chat_store,
            &fresh.chat,
        ),
        (
            StartPart::PermissionStore,
            StoreName::Permissions,
            &titles.permission_store,
            &fresh.permissions,
        ),
    ] {
        starter.fail(cx, failure(part));
        assert_eq!(label(cx, "start-fresh").as_ref(), Some(&fresh.action));
        click(cx, "start-fresh");
        assert!(starter.asked().is_empty(), "it asks first");
        assert_eq!(label(cx, "start-title").as_ref(), Some(&fresh.question));
        let effect = fresh.effect.replace("{file}", "store");
        assert_eq!(label(cx, "start-detail"), Some(effect));
        click(cx, "start-fresh-cancel");
        assert_eq!(label(cx, "start-title").as_ref(), Some(title));
        click(cx, "start-fresh");
        click(cx, "start-fresh-confirm");
        assert_eq!(starter.asked(), [StartRequest::StartFresh(store)]);
    }
    starter.fail(cx, failure(StartPart::DataFolder));
    assert!(!has(cx, "start-fresh"), "I must not lose the folder");
}

#[gpui::test]
fn an_invalid_agent_choice_offers_pi_and_hermes(cx: &mut TestAppContext) {
    let (_view, cx, mut starter) = open(cx);
    let said = "The saved agent choice is \"pie\", which is neither Pi nor Hermes.";
    for (id, kind) in [
        ("start-use-pi", RuntimeKind::Pi),
        ("start-use-hermes", RuntimeKind::Hermes),
    ] {
        let failure = StartFailure::new(StartPart::AgentChoice, &anyhow::anyhow!(ERROR));
        let cause = StartCause::UnknownAgent("pie".to_owned());
        starter.fail(cx, failure.because(cause));
        assert_eq!(label(cx, "start-title").as_deref(), Some(said));
        assert!(!has(cx, "start-detail"));
        assert!(!has(cx, "start-try-again"), "it would fail again");
        assert!(has(cx, "start-copy"));
        assert_eq!(label(cx, id), Some(format!("Use {kind}")));
        click(cx, id);
        assert_eq!(starter.asked(), [StartRequest::ChooseAgent(kind)]);
    }
}

/// The raw error is for the details: I read what to do.
#[gpui::test]
fn no_home_folder_says_how_to_name_one(cx: &mut TestAppContext) {
    let (_view, cx, starter) = open(cx);
    let failure = StartFailure::new(StartPart::Settings, &anyhow::anyhow!(ERROR));
    starter.fail(cx, failure.because(StartCause::NoHomeFolder));
    let texts = &desktop().start;
    assert_eq!(
        label(cx, "start-title").as_ref(),
        Some(&texts.titles.settings)
    );
    assert_eq!(label(cx, "start-detail").as_ref(), Some(&texts.no_home));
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

fn draft(conversation: Option<&str>, id: Option<&str>, text: &str) -> Draft {
    Draft {
        conversation: conversation.map(str::to_owned),
        id: id.map(str::to_owned),
        text: text.to_owned(),
    }
}

/// Lets the time pass after which the box is saved.
fn stop_typing(cx: &mut VisualTestContext) {
    let wait = desktop().start.save_draft_after;
    cx.executor().advance_clock(wait);
    cx.run_until_parked();
}

#[gpui::test]
fn the_box_is_saved_when_i_stop_typing(cx: &mut TestAppContext) {
    let (_view, cx, mut starter) = open(cx);
    cx.simulate_input("Book");
    stop_typing(cx);
    assert!(starter.save_drafts().1.is_empty(), "no folder yet");

    starter.open_folder(cx, Vec::new());
    assert_eq!(starter.save_drafts().1, [draft(None, None, "Book")]);
    cx.simulate_input(" the ferry");
    assert_eq!(starter.save_drafts().1, [draft(None, None, "Book")]);
    stop_typing(cx);
    assert_eq!(
        starter.save_drafts().1,
        [draft(None, None, "Book the ferry")]
    );
}

/// A draft of the last run comes back in the chat it was for, before what I typed meanwhile. A
/// message that EVY never took comes with it.
#[gpui::test]
fn the_drafts_of_the_last_run_come_back_in_the_box(cx: &mut TestAppContext) {
    let (view, cx, mut starter) = open(cx);
    cx.simulate_input("typed now");
    let left = vec![
        draft(Some("c1"), None, "typed then"),
        draft(Some("c1"), Some("m1"), "sent then"),
    ];
    starter.open_folder(cx, left);
    let all = "sent then\ntyped then\ntyped now";
    assert_eq!(typed(&view, cx), all);
    assert_eq!(starter.save_drafts().1, [draft(Some("c1"), None, all)]);

    let _engine = starter.start(cx);
    let app = view.read_with(cx, |view, _| view.app().cloned()).unwrap();
    assert_eq!(composer_text(&app, cx), all);
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("c1"));
    cx.simulate_input("!");
    assert_eq!(composer_text(&app, cx), format!("{all}!"));
}

/// A message I sent is a draft until EVY takes it, also when EVY fails first.
#[gpui::test]
fn a_message_is_a_draft_until_evy_takes_it(cx: &mut TestAppContext) {
    let (view, cx, mut starter) = open(cx);
    starter.open_folder(cx, Vec::new());
    let mut engine = starter.start(cx);
    let mut send = |cx: &mut VisualTestContext, text: &str| {
        cx.simulate_input(text);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        engine.sent().remove(0)
    };
    let taken = send(cx, "first");
    let refused = send(cx, "second");
    let lost = send(cx, "third");
    let chat = taken.conversation_id.as_str();
    let sent = |prompt: &WaitingPrompt| draft(Some(chat), Some(&prompt.message_id), &prompt.text);
    assert_eq!(
        starter.save_drafts().1,
        [sent(&taken), sent(&refused), sent(&lost)]
    );

    engine.set_snapshot(|s| s.waiting = vec![taken.clone()]);
    cx.run_until_parked();
    assert_eq!(starter.save_drafts().1, [sent(&refused), sent(&lost)]);

    engine.send(Event::PromptRefused {
        message_id: refused.message_id.clone(),
        conversation_id: chat.to_owned(),
        text: refused.text,
        reason: PromptRefusal::NotSaved,
    });
    cx.run_until_parked();
    let back = draft(Some(chat), None, "second");
    assert_eq!(starter.save_drafts().1, [sent(&lost), back]);

    starter.fail(cx, failure(StartPart::ChatStore));
    assert_eq!(typed(&view, cx), "third\nsecond");
    let all = draft(Some(chat), None, "third\nsecond");
    assert_eq!(starter.save_drafts().1, [all]);
}

/// EVY gives back all I asked for in a task it could not check. It is saved like what I typed.
#[gpui::test]
fn the_text_of_a_stopped_task_is_a_draft_again(cx: &mut TestAppContext) {
    let (_view, cx, mut starter) = open(cx);
    starter.open_folder(cx, Vec::new());
    let mut engine = starter.start(cx);
    cx.simulate_input("book it");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let sent = engine.sent().remove(0);
    let chat = sent.conversation_id.as_str();
    engine.set_snapshot(|s| s.waiting = vec![sent.clone()]);
    cx.run_until_parked();
    assert!(starter.save_drafts().1.is_empty(), "EVY has it");

    engine.send(Event::TurnFailed {
        conversation_id: chat.to_owned(),
        error: "EVY stopped the task.".into(),
        cancelled: false,
        said: false,
        returned: Some(sent.text.clone()),
    });
    cx.run_until_parked();
    stop_typing(cx);
    assert_eq!(
        starter.save_drafts().1,
        [draft(Some(chat), None, "book it")]
    );
}

/// Quitting waits for what I typed last to be saved, and only for as long as it can be.
#[gpui::test]
fn quitting_saves_the_box_first(cx: &mut TestAppContext) {
    let (view, cx, mut starter) = open(cx);
    starter.open_folder(cx, Vec::new());
    let mut engine = starter.start(cx);
    cx.simulate_input("half a thought");
    let app = view.read_with(cx, |view, _| view.app().cloned()).unwrap();
    let state = |cx: &mut VisualTestContext| app.read_with(cx, |app, _| app.shutdown_state());
    cx.dispatch_action(Quit);
    cx.run_until_parked();
    assert_eq!(state(cx), ShutdownState::Running, "the draft is on its way");
    assert_eq!(
        starter.save_drafts().1,
        [draft(None, None, "half a thought")]
    );
    cx.run_until_parked();
    assert_eq!(state(cx), ShutdownState::Closing);
    assert!(matches!(engine.commands()[..], [Command::Shutdown]));
}

/// The text in the app's box.
fn app_box(view: &Entity<StartView>, cx: &mut VisualTestContext) -> String {
    let app = view.read_with(cx, |view, _| view.app().cloned()).unwrap();
    composer_text(&app, cx)
}

/// Quits, with the drafts saved as the starter does. Returns what is saved.
fn quit(cx: &mut VisualTestContext, starter: &mut Starter) -> Vec<Draft> {
    cx.dispatch_action(Quit);
    cx.run_until_parked();
    let saved = starter.save_drafts().1;
    cx.run_until_parked();
    saved
}

#[gpui::test]
fn each_chat_keeps_its_own_draft_across_a_quit(cx: &mut TestAppContext) {
    let saved = {
        let (view, cx, mut starter) = open(cx);
        starter.open_folder(cx, Vec::new());
        let engine = starter.start(cx);
        add_conversation(&engine.store, me(), "c1", "Ferry plans", 1_000);
        add_conversation(&engine.store, me(), "c2", "Groceries", 500);
        engine.send(Event::StoreChanged);
        cx.run_until_parked();
        cx.simulate_input("new");
        for (row, text) in [("conversation-c1", "ferry"), ("conversation-c2", "milk")] {
            click(cx, row);
            assert_eq!(app_box(&view, cx), "");
            cx.simulate_input(text);
        }
        // Each is saved as I leave its chat, and the last one as I quit.
        let left = [draft(None, None, "new"), draft(Some("c1"), None, "ferry")];
        assert_eq!(starter.save_drafts().1, left);
        quit(cx, &mut starter)
    };
    let last = draft(Some("c2"), None, "milk");
    assert_eq!(saved.last(), Some(&last));
    assert_eq!(saved.len(), 3);

    let (view, cx, mut starter) = open(cx);
    starter.open_folder(cx, saved.clone());
    assert_eq!(typed(&view, cx), "milk");
    let _engine = starter.start(cx);
    assert_eq!(app_box(&view, cx), "milk");
    // Its chat is not in this store: the draft lists it.
    click(cx, "conversation-c1");
    assert_eq!(app_box(&view, cx), "ferry");
    click(cx, "new-chat");
    assert_eq!(app_box(&view, cx), "new");
    assert_eq!(starter.save_drafts().1, saved);

    // An empty box is no draft.
    cx.simulate_keystrokes("backspace backspace backspace");
    click(cx, "conversation-c2");
    assert_eq!(starter.save_drafts().1, saved[1..]);
}

/// The store failed, so the message comes back and the start screen shows. The folder still takes it.
#[gpui::test]
fn a_refused_message_survives_quitting_with_no_store_open(cx: &mut TestAppContext) {
    let saved = {
        let (view, cx, mut starter) = open(cx);
        starter.open_folder(cx, Vec::new());
        let mut engine = starter.start(cx);
        cx.simulate_input("book it");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let sent = engine.sent().remove(0);
        click(cx, "new-chat");
        cx.simulate_input("another");
        engine.send(Event::PromptRefused {
            message_id: sent.message_id,
            conversation_id: sent.conversation_id.clone(),
            text: sent.text,
            reason: PromptRefusal::NotSaved,
        });
        cx.run_until_parked();
        starter.fail(cx, failure(StartPart::ChatStore));
        assert_eq!(typed(&view, cx), "another");
        let saved = quit(cx, &mut starter);
        let back = draft(Some(&sent.conversation_id), None, "book it");
        assert_eq!(saved, [back, draft(None, None, "another")]);
        saved
    };
    let (view, cx, mut starter) = open(cx);
    starter.open_folder(cx, saved.clone());
    starter.fail(cx, failure(StartPart::ChatStore));
    assert_eq!(typed(&view, cx), "another");
    let _engine = starter.start(cx);
    let chat = saved[0].conversation.clone().unwrap();
    click(cx, &format!("conversation-{chat}"));
    assert_eq!(app_box(&view, cx), "book it");
    assert_eq!(starter.save_drafts().1, saved);
}

/// It goes behind what the last run left in the chat on screen, and to no other chat.
#[gpui::test]
fn text_typed_while_the_stores_open_is_kept(cx: &mut TestAppContext) {
    let (view, cx, mut starter) = open(cx);
    cx.simulate_input("typed first");
    let ferry = draft(Some("c1"), None, "ferry");
    starter.open_folder(cx, vec![ferry.clone(), draft(Some("c2"), None, "milk")]);
    cx.simulate_input(", then more");
    let _engine = starter.start(cx);
    let all = "milk\ntyped first, then more";
    assert_eq!(app_box(&view, cx), all);
    stop_typing(cx);
    let saved = [ferry, draft(Some("c2"), None, all)];
    assert_eq!(starter.save_drafts().1, saved);
}

#[gpui::test]
fn an_accepted_message_removes_its_draft(cx: &mut TestAppContext) {
    let (_view, cx, mut starter) = open(cx);
    let other = draft(Some("c1"), None, "ferry");
    starter.open_folder(cx, vec![other.clone(), draft(Some("c2"), None, "milk")]);
    let mut engine = starter.start(cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let sent = engine.sent().remove(0);
    assert_eq!(sent.conversation_id, "c2");
    let on_its_way = draft(Some("c2"), Some(&sent.message_id), "milk");
    assert_eq!(starter.save_drafts().1, [other.clone(), on_its_way]);
    engine.set_snapshot(|s| s.waiting = vec![sent]);
    cx.run_until_parked();
    assert_eq!(starter.save_drafts().1, [other]);
}

#[gpui::test]
fn with_no_data_folder_the_text_stays_in_the_box(cx: &mut TestAppContext) {
    let (view, cx, mut starter) = open(cx);
    cx.simulate_input("Book the ferry");
    for part in [StartPart::InUse, StartPart::DataFolder] {
        starter.fail(cx, failure(part));
        stop_typing(cx);
        cx.simulate_keystrokes("enter");
        assert_eq!(typed(&view, cx), "Book the ferry", "{part:?}");
        assert!(starter.save_drafts().1.is_empty(), "{part:?}");
    }
    starter.open_folder(cx, Vec::new());
    let _engine = starter.start(cx);
    assert_eq!(app_box(&view, cx), "Book the ferry");
    let kept = [draft(None, None, "Book the ferry")];
    assert_eq!(starter.save_drafts().1, kept);
}
