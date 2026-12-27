//! The window's root. Until EVY has started it shows an empty chat with the box where I type, or what
//! stopped the start and what I can do about it. Then it shows the [`AppView`].
//!
//! It talks to the starter through its channels ([`evy_host::engine::Engine::starter`]) and asks for
//! the first try as it is built. The last result stands: a failure while EVY runs takes the
//! [`AppView`] away again.
//!
//! It also keeps my drafts (`Drafts`): it saves the box when I stop typing, when a message comes
//! back, when I open another chat and when I quit, and fills the boxes with what the last run left.

use evy_contracts::fill;
use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::{Draft, StartCause, StartFailure, StartPart, StartRequest, StoreName};
use evy_host::engine::EngineHandle;
use gpui::{
    AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::input::{Enter, InputEvent, TextareaState};
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use tokio::sync::{mpsc, watch};

use crate::actions::{FitScreen, Quit, ToggleFullscreen};
use crate::app_view::{AppView, ShutdownState};
use crate::chat_view::{ChatEvent, ChatView};
use crate::chrome::WindowChrome as _;
use crate::drafts::{self, Boxes, Drafts};
use crate::settings::{DesktopSettings, current, desktop, window_title};
use crate::{composer, gone};

/// The window's ends of the starter's channels.
#[derive(Debug)]
pub struct StarterEnds {
    pub requests: mpsc::UnboundedSender<StartRequest>,
    pub results: mpsc::UnboundedReceiver<Result<EngineHandle, StartFailure>>,
    pub drafts: watch::Receiver<Vec<Draft>>,
}

#[derive(Debug)]
enum Shown {
    Opening,
    Failed(StartFailure),
    App {
        app: Entity<AppView>,
        /// What its chat tells about my drafts.
        _chat: Subscription,
    },
}

#[derive(Debug)]
pub struct StartView {
    settings: &'static DesktopSettings,
    requests: mpsc::UnboundedSender<StartRequest>,
    shown: Shown,
    /// The box while there is no [`AppView`], which has its own.
    composer: Entity<TextareaState>,
    /// The chat the box belongs to, while there is no [`AppView`] (`None`: a new one).
    chat: Option<String>,
    /// The boxes of the other chats, while there is no [`AppView`].
    boxes: Boxes,
    drafts: Drafts,
    /// Saves the box once I stopped typing.
    saving: Option<Task<()>>,
    /// I quit, and the drafts are being saved.
    quitting: Option<Task<()>>,
    /// The details of the failure on screen are on the clipboard.
    copied: bool,
    /// The start screen asks whether to start without this store.
    confirming: Option<StoreName>,
    focus_handle: FocusHandle,
    _pumps: [Task<()>; 2],
    _subscriptions: Vec<Subscription>,
}

impl StartView {
    pub fn new(ends: StarterEnds, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let StarterEnds {
            requests,
            results,
            drafts,
        } = ends;
        let settings = current(cx);
        let composer = composer::input(settings, window, cx);
        let subscriptions = vec![cx.subscribe(&composer, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.save_soon(cx);
                cx.notify();
            }
        })];
        let view = StartView {
            settings,
            shown: Shown::Opening,
            composer,
            chat: None,
            boxes: Boxes::default(),
            saving: None,
            quitting: None,
            copied: false,
            confirming: None,
            focus_handle: cx.focus_handle(),
            _pumps: [
                Self::pump_results(results, window, cx),
                Self::fill_box(drafts.clone(), window, cx),
            ],
            drafts: Drafts::new(requests.clone(), drafts),
            requests,
            _subscriptions: subscriptions,
        };
        view.close_with_the_window(window, cx);
        view.ask(StartRequest::Start);
        view
    }

    /// A starter that is gone has said so on the results channel, by closing it.
    fn ask(&self, request: StartRequest) {
        if self.requests.send(request).is_err() {
            eprintln!("evy: the task that starts EVY is gone");
        }
    }

    fn pump_results(
        mut results: mpsc::UnboundedReceiver<Result<EngineHandle, StartFailure>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let next = results.recv().await;
                let gone = next.is_none();
                let result = next.unwrap_or_else(|| {
                    let error = anyhow::anyhow!("the task that starts EVY ended");
                    Err(StartFailure::new(StartPart::Host, &error))
                });
                let shown = cx
                    .update(|window, cx| this.update(cx, |view, cx| view.show(result, window, cx)));
                // The window or the view is gone, or nothing more comes.
                if gone || !matches!(shown, Ok(Ok(()))) {
                    return;
                }
            }
        })
    }

    /// Fills the box as soon as the drafts of the last run can be read.
    fn fill_box(
        mut drafts: watch::Receiver<Vec<Draft>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            if drafts.changed().await.is_err() {
                return;
            }
            let read =
                cx.update(|window, cx| this.update(cx, |view, cx| view.read_drafts(window, cx)));
            if !matches!(read, Ok(Ok(()))) {
                eprintln!("evy: the window closed before the drafts were read");
            }
        })
    }

    /// Puts the drafts of the last run in the boxes. The one of the last chat is on screen, before what I
    /// typed meanwhile.
    fn read_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(left) = self.drafts.read() else {
            return;
        };
        if let Some((chat, _)) = left.last() {
            self.chat.clone_from(chat);
        }
        drop(self.drafts.take_sent());
        self.put_in_boxes(left, window, cx);
        self.save_box(cx);
    }

    /// Puts each text in the start view's box of its chat, before what is there. Saves all but the one
    /// on screen.
    fn put_in_boxes(
        &mut self,
        texts: Vec<(Option<String>, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (chat, text) in texts {
            if chat == self.chat {
                let typed = self.composer.read(cx).value();
                composer::set_text(&self.composer, drafts::join([&*text, &typed]), window, cx);
            } else {
                let all = self.boxes.put_before(chat.clone(), &text, None);
                self.drafts.save_box(chat, &all);
            }
        }
    }

    fn save_soon(&mut self, cx: &Context<Self>) {
        let stopped = (cx.background_executor()).timer(self.settings.start.save_draft_after);
        self.saving = Some(cx.spawn(async move |this, cx| {
            stopped.await;
            gone::update(&this, cx, |view, cx| view.save_box(cx));
        }));
    }

    /// Saves the box that is on screen.
    fn save_box(&mut self, cx: &Context<Self>) {
        self.saving = None;
        let (chat, input) = match self.app() {
            Some(app) => {
                let chat = app.read(cx).chat().read(cx);
                let open = chat.open_conversation().map(str::to_owned);
                (open, chat.composer().clone())
            }
            None => (self.chat.clone(), self.composer.clone()),
        };
        let text = input.read(cx).value();
        self.drafts.save_box(chat, &text);
    }

    fn on_chat(&mut self, event: &ChatEvent, cx: &Context<Self>) {
        match event {
            ChatEvent::BoxChanged | ChatEvent::OpenChanged(_) => self.save_soon(cx),
            ChatEvent::BoxKept { chat, text } => self.drafts.save_box(chat.clone(), text),
            // The message is a draft of its own before its text leaves the one of the box.
            ChatEvent::Sent(prompt) => {
                self.drafts.sent(prompt);
                self.save_box(cx);
            }
            // The box may have the message back.
            ChatEvent::Answered(id) => {
                self.save_box(cx);
                self.drafts.answered(id);
            }
            ChatEvent::OpenSettings(_) => {}
        }
    }

    fn show(
        &mut self,
        result: Result<EngineHandle, StartFailure>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing(cx) {
            return;
        }
        // The folder was opened before the result, whichever of the two is heard first.
        self.read_drafts(window, cx);
        match result {
            Ok(handle) => self.show_app(handle, window, cx),
            Err(failure) => self.show_failure(failure, window, cx),
        }
        self.copied = false;
        self.confirming = None;
        cx.notify();
    }

    fn show_app(&mut self, handle: EngineHandle, window: &mut Window, cx: &mut Context<Self>) {
        let (name, id, dir) = {
            let host = handle.snapshot.borrow();
            (
                host.name.clone(),
                host.host_id.clone(),
                host.data_dir.clone(),
            )
        };
        eprintln!("evy: host {name} ({id}) started in {}", dir.display());
        window.set_window_title(&window_title(&name));
        let app = cx.new(|cx| AppView::new(handle, window, cx));
        let typed = self.composer.read(cx).value();
        let chat = app.read(cx).chat().clone();
        let boxes = std::mem::take(&mut self.boxes);
        chat.update(cx, |chat, cx| {
            chat.open(self.chat.take(), window, cx);
            chat.set_draft(&typed, window, cx);
            chat.set_boxes(boxes);
        });
        app.update(cx, AppView::list_drafts);
        let events = cx.subscribe(&chat, |this, _: Entity<ChatView>, event, cx| {
            this.on_chat(event, cx);
        });
        self.shown = Shown::App { app, _chat: events };
        self.close_with_the_window(window, cx);
    }

    fn show_failure(&mut self, failure: StartFailure, window: &mut Window, cx: &mut Context<Self>) {
        eprintln!("evy: {:?}: {failure}", failure.part);
        if let Shown::App { app, .. } = &self.shown {
            let chat = app.read(cx).chat().read(cx);
            self.chat = chat.open_conversation().map(str::to_owned);
            let typed = chat.composer().read(cx).value().to_string();
            self.boxes = chat.boxes().clone();
            composer::set_text(&self.composer, typed, window, cx);
            // Nobody answers for a message on its way any more.
            let sent = self.drafts.take_sent();
            self.put_in_boxes(sent, window, cx);
            (self.composer).update(cx, |state, cx| state.focus(window, cx));
        }
        let saves = !unsaved(&failure);
        self.shown = Shown::Failed(failure);
        self.save_box(cx);
        if self.quitting.is_some() && !saves {
            self.finish_quit(cx);
        }
    }

    /// The app, once EVY has started.
    pub fn app(&self) -> Option<&Entity<AppView>> {
        match &self.shown {
            Shown::App { app, .. } => Some(app),
            Shown::Opening | Shown::Failed(_) => None,
        }
    }

    /// The box while EVY has not started.
    pub fn composer(&self) -> &Entity<TextareaState> {
        &self.composer
    }

    fn closing(&self, cx: &Context<Self>) -> bool {
        (self.app()).is_some_and(|app| app.read(cx).shutdown_state() != ShutdownState::Running)
    }

    /// Closing the window quits, and is refused while there is something to finish first.
    fn close_with_the_window(&self, window: &Window, cx: &Context<Self>) {
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            this.update(cx, |this, cx| {
                this.begin_shutdown(cx);
                match this.app() {
                    Some(app) => app.read(cx).shutdown_state() == ShutdownState::Finished,
                    None => this.quitting.is_none(),
                }
            })
            .unwrap_or(true)
        });
    }

    /// Saves the drafts, stops EVY if it has started and quits. Safe to call repeatedly.
    pub fn begin_shutdown(&mut self, cx: &mut Context<Self>) {
        if self.quitting.is_some() {
            return;
        }
        self.save_box(cx);
        if self.nothing_to_save(cx) {
            return self.finish_quit(cx);
        }
        let mut saved = self.drafts.saved.clone();
        let cap = cx.background_executor().timer(desktop().shutdown.cap);
        self.quitting = Some(cx.spawn(async move |this, cx| {
            let all = async {
                while saved.changed().await.is_ok() {
                    let done = this.read_with(cx, Self::nothing_to_save);
                    if done.unwrap_or(true) {
                        break;
                    }
                }
            };
            tokio::select! {
                biased;
                () = all => {}
                () = cap => {}
            }
            gone::update(&this, cx, Self::finish_quit);
        }));
    }

    /// Whether every draft is saved, or none can be.
    fn nothing_to_save(&self, cx: &gpui::App) -> bool {
        if matches!(&self.shown, Shown::Failed(failure) if unsaved(failure)) {
            return true;
        }
        (self.drafts.all_saved()).unwrap_or_else(|| self.composer.read(cx).value().is_empty())
    }

    fn finish_quit(&mut self, cx: &mut Context<Self>) {
        match self.app().cloned() {
            Some(app) => app.update(cx, AppView::begin_shutdown),
            None => cx.quit(),
        }
    }

    fn start(&mut self, request: StartRequest, cx: &mut Context<Self>) {
        self.shown = Shown::Opening;
        self.confirming = None;
        self.ask(request);
        cx.notify();
    }

    fn confirm(&mut self, store: Option<StoreName>, cx: &mut Context<Self>) {
        self.confirming = store;
        cx.notify();
    }

    fn copy_details(&mut self, cx: &mut Context<Self>) {
        let Shown::Failed(failure) = &self.shown else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(details(failure)));
        self.copied = true;
        cx.notify();
    }

    /// The second line of the start screen.
    fn detail(&self, failure: &StartFailure) -> Option<String> {
        let texts = &self.settings.start;
        let at = |template: &str| {
            let path = failure.path.as_ref()?.display().to_string();
            Some(fill(template, &[("path", &path)]))
        };
        if failure.cause == Some(StartCause::NoHomeFolder) {
            return Some(texts.no_home.clone());
        }
        match failure.part {
            // Their titles say it all.
            StartPart::InUse | StartPart::AgentChoice => None,
            StartPart::DataFolder => at(&texts.folder),
            StartPart::ChatStore | StartPart::PermissionStore => at(&texts.file),
            // They have no file, so the error is what says where to look.
            StartPart::Settings | StartPart::Sync | StartPart::Host => Some(failure.error.clone()),
        }
    }

    /// What stopped the start, and what I can do about it.
    fn render_failure(
        &self,
        failure: &StartFailure,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let texts = &self.settings.start;
        let actions = &texts.actions;
        let mut buttons = if failure.part == StartPart::AgentChoice {
            let ids = [
                ("start-use-pi", RuntimeKind::Pi),
                ("start-use-hermes", RuntimeKind::Hermes),
            ];
            let choice = ids.map(|(id, kind)| {
                let label = fill(&actions.choose, &[("agent", kind.display_name())]);
                Self::button(id, &label, cx, move |this, cx| {
                    this.start(StartRequest::ChooseAgent(kind), cx);
                })
            });
            choice.into()
        } else {
            let again = Self::button("start-try-again", &actions.try_again, cx, |this, cx| {
                this.start(StartRequest::Start, cx);
            });
            vec![again.primary()]
        };
        if let Some(store) = failure.part.store() {
            let label = &texts.fresh.of(store).action;
            buttons.push(Self::button("start-fresh", label, cx, move |this, cx| {
                this.confirm(Some(store), cx);
            }));
        }
        // Another EVY is no fault to report.
        if failure.part != StartPart::InUse {
            let label = if self.copied {
                &actions.copied
            } else {
                &actions.copy
            };
            buttons.push(Self::button("start-copy", label, cx, Self::copy_details));
        }
        self.render_card(texts.titles.of(failure), self.detail(failure), buttons)
    }

    /// Asks once more before the files of `store` are moved aside.
    fn render_question(
        &self,
        store: StoreName,
        failure: &StartFailure,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let texts = &self.settings.start;
        let fresh = texts.fresh.of(store);
        let file = (failure.path.as_ref()).and_then(|path| path.file_name());
        let file = file.map_or_default(|name| name.to_string_lossy());
        let effect = fill(&fresh.effect, &[("file", &file)]);
        let buttons = vec![
            Self::button("start-fresh-confirm", &fresh.action, cx, move |this, cx| {
                this.start(StartRequest::StartFresh(store), cx);
            })
            .danger(),
            Self::button(
                "start-fresh-cancel",
                &texts.actions.cancel,
                cx,
                |this, cx| {
                    this.confirm(None, cx);
                },
            ),
        ];
        self.render_card(fresh.question.clone(), Some(effect), buttons)
    }

    fn button(
        id: &'static str,
        label: &str,
        cx: &Context<Self>,
        act: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Button {
        (Button::new(id).small().label(label.to_owned()))
            .on_click(cx.listener(move |this, _, _, cx| act(this, cx)))
    }

    fn render_card(
        &self,
        title: String,
        detail: Option<String>,
        buttons: Vec<Button>,
    ) -> impl IntoElement + use<> {
        let t = &self.settings.theme;
        let line = |id: &'static str, text: String| {
            let text = SharedString::from(text);
            (div().id(id).test_support())
                .aria_label(text.clone())
                .child(text)
        };
        v_flex().size_full().items_center().justify_center().child(
            v_flex()
                .id("start-failure")
                .test_support()
                .block_mouse_except_scroll()
                .max_w(composer::content_max_width(self.settings))
                .p(t.spacing.xxl)
                .gap(t.spacing.lg)
                .rounded(t.radii.large)
                .bg(t.palette.panel)
                .border(t.border_width)
                .border_color(t.palette.border_strong)
                .child(
                    line("start-title", title)
                        .text_size(t.text.message)
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .when_some(detail, |el, detail| {
                    el.child(
                        line("start-detail", detail)
                            .text_size(t.text.normal)
                            .text_color(t.palette.secondary_foreground),
                    )
                })
                .child(h_flex().flex_wrap().gap(t.spacing.md).children(buttons)),
        )
    }

    /// The frame of the app, with an empty chat or the failure in it.
    fn render_start(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (l, t) = (&self.settings.layout, &self.settings.theme);
        let texts = &self.settings.start;
        let (hint, body) = match &self.shown {
            Shown::Failed(failure) => (
                if unsaved(failure) {
                    &texts.not_saved
                } else {
                    &texts.not_started
                },
                match self.confirming {
                    Some(store) => (self.render_question(store, failure, cx)).into_any_element(),
                    None => self.render_failure(failure, cx).into_any_element(),
                },
            ),
            Shown::Opening | Shown::App { .. } => (
                &texts.opening,
                composer::empty_chat(self.settings, None).into_any_element(),
            ),
        };
        let send = Button::new("send")
            .primary()
            .small()
            .label("Send")
            .disabled(true);
        h_flex()
            .size_full()
            .child(
                div()
                    .w(px(l.sidebar.width))
                    .flex_none()
                    .h_full()
                    .bg(t.palette.panel)
                    .border_r(t.border_width)
                    .border_color(t.palette.border)
                    .child(div().id("start-titlebar").titlebar_strip(window, cx)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(div().id("start-header").titlebar_strip(window, cx))
                    .child(div().flex_1().min_h_0().child(body))
                    .child(composer::frame(
                        self.settings,
                        &self.composer,
                        hint.clone().into(),
                        t.palette.yellow,
                        [send],
                    )),
            )
    }
}

/// Whether EVY has no data folder of its own after `failure`, so that it cannot save my drafts.
fn unsaved(failure: &StartFailure) -> bool {
    matches!(
        failure.part,
        StartPart::Settings | StartPart::DataFolder | StartPart::InUse
    )
}

/// What **Copy the details** copies.
fn details(failure: &StartFailure) -> String {
    let part = format!("{:?}", failure.part);
    let path = (failure.path.as_ref()).map_or_default(|path| format!("File: {}\n", path.display()));
    format!("Part: {part}\n{path}Error: {}", failure.error)
}

impl Focusable for StartView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for StartView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.settings.theme.palette;
        if let Shown::App { app, .. } = &self.shown {
            // Before the app sees it: the drafts are saved first.
            return div()
                .size_full()
                .capture_action(cx.listener(|this, _: &Quit, _, cx| {
                    this.begin_shutdown(cx);
                    cx.stop_propagation();
                }))
                .child(app.clone())
                .into_any_element();
        }
        div()
            .id("start")
            .key_context("EvyApp")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &Quit, _, cx| this.begin_shutdown(cx)))
            .on_action(|_: &ToggleFullscreen, window, _| window.toggle_fullscreen())
            .on_action(|_: &FitScreen, window, _| {
                if !window.is_fullscreen() {
                    window.zoom_window();
                }
            })
            // The box submits on Enter by propagating the action, which would type a new line.
            .on_action(|_: &Enter, _, _| {})
            .size_full()
            .bg(p.background)
            .text_color(p.foreground)
            .child(self.render_start(window, cx))
            .into_any_element()
    }
}
