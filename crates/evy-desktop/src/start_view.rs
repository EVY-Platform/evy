//! The window's root. Until EVY has started it shows an empty chat with the box where I type, or what
//! stopped the start and what I can do about it. Then it shows the [`AppView`].
//!
//! It talks to the starter through its channels ([`evy_host::engine::Engine::starter`]) and asks for
//! the first try as it is built. The last result stands: a failure while EVY runs takes the
//! [`AppView`] away again.

use evy_host::api::{StartFailure, StartPart, StartRequest};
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
use tokio::sync::mpsc;

use crate::actions::{FitScreen, Quit, ToggleFullscreen};
use crate::app_view::{AppView, ShutdownState};
use crate::chrome::WindowChrome as _;
use crate::settings::{DesktopSettings, current};
use crate::{composer, window_title};

/// The window's ends of the starter's channels.
#[derive(Debug)]
pub struct StarterEnds {
    pub requests: mpsc::UnboundedSender<StartRequest>,
    pub results: mpsc::UnboundedReceiver<Result<EngineHandle, StartFailure>>,
}

#[derive(Debug)]
enum Shown {
    Opening,
    Failed(StartFailure),
    App(Entity<AppView>),
}

#[derive(Debug)]
pub struct StartView {
    settings: &'static DesktopSettings,
    requests: mpsc::UnboundedSender<StartRequest>,
    shown: Shown,
    /// The box while there is no [`AppView`], which has its own.
    composer: Entity<TextareaState>,
    /// The details of the failure on screen are on the clipboard.
    copied: bool,
    focus_handle: FocusHandle,
    _results: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl StartView {
    pub fn new(ends: StarterEnds, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let StarterEnds { requests, results } = ends;
        let settings = current(cx);
        let composer = composer::input(settings, window, cx);
        let subscriptions = vec![cx.subscribe(&composer, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })];
        let view = StartView {
            settings,
            requests,
            shown: Shown::Opening,
            composer,
            copied: false,
            focus_handle: cx.focus_handle(),
            _results: Self::pump_results(results, window, cx),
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

    fn show(
        &mut self,
        result: Result<EngineHandle, StartFailure>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing(cx) {
            return;
        }
        match result {
            Ok(handle) => self.show_app(handle, window, cx),
            Err(failure) => self.show_failure(failure, window, cx),
        }
        self.copied = false;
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
        chat.update(cx, |chat, cx| chat.set_draft(&typed, window, cx));
        self.shown = Shown::App(app);
        self.close_with_the_window(window, cx);
    }

    fn show_failure(&mut self, failure: StartFailure, window: &mut Window, cx: &mut Context<Self>) {
        eprintln!("evy: {:?}: {failure}", failure.part);
        if let Shown::App(app) = &self.shown {
            let typed = app.read(cx).chat().read(cx).composer().read(cx).value();
            self.composer.update(cx, |state, cx| {
                state.set_value(typed, window, cx);
                state.focus(window, cx);
            });
        }
        self.shown = Shown::Failed(failure);
    }

    /// The app, once EVY has started.
    pub fn app(&self) -> Option<&Entity<AppView>> {
        match &self.shown {
            Shown::App(app) => Some(app),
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

    /// Closing the window quits, and is refused while EVY has something to finish first.
    fn close_with_the_window(&self, window: &Window, cx: &Context<Self>) {
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            this.update(cx, |this, cx| {
                this.begin_shutdown(cx);
                (this.app())
                    .is_none_or(|app| app.read(cx).shutdown_state() == ShutdownState::Finished)
            })
            .unwrap_or(true)
        });
    }

    /// Stops EVY and quits, or quits at once when it has not started. Safe to call repeatedly.
    pub fn begin_shutdown(&mut self, cx: &mut Context<Self>) {
        match self.app().cloned() {
            Some(app) => app.update(cx, AppView::begin_shutdown),
            None => cx.quit(),
        }
    }

    fn try_again(&mut self, cx: &mut Context<Self>) {
        self.shown = Shown::Opening;
        self.ask(StartRequest::Start);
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
            Some(evy_contracts::fill(template, &[("path", &path)]))
        };
        match failure.part {
            StartPart::InUse => None,
            StartPart::DataFolder => at(&texts.folder),
            StartPart::ChatStore | StartPart::PermissionStore => at(&texts.file),
            // They have no file, so the error is what says where to look.
            StartPart::Settings | StartPart::AgentChoice | StartPart::Sync | StartPart::Host => {
                Some(failure.error.clone())
            }
        }
    }

    fn render_failure(
        &self,
        failure: &StartFailure,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let t = &self.settings.theme;
        let texts = &self.settings.start;
        let title: SharedString = texts.titles.of(failure.part).to_owned().into();
        let try_again = Button::new("start-try-again")
            .small()
            .primary()
            .label(texts.actions.try_again.clone())
            .on_click(cx.listener(|this, _, _, cx| this.try_again(cx)));
        let copy = (failure.part != StartPart::InUse).then(|| {
            let label = if self.copied {
                &texts.actions.copied
            } else {
                &texts.actions.copy
            };
            Button::new("start-copy")
                .small()
                .label(label.clone())
                .on_click(cx.listener(|this, _, _, cx| this.copy_details(cx)))
        });
        let line = |id: &'static str, text: SharedString| {
            div()
                .id(id)
                .test_support()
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
                .when_some(self.detail(failure), |el, detail| {
                    el.child(
                        line("start-detail", detail.into())
                            .text_size(t.text.normal)
                            .text_color(t.palette.secondary_foreground),
                    )
                })
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap(t.spacing.md)
                        .child(try_again)
                        .children(copy),
                ),
        )
    }

    /// The frame of the app, with an empty chat or the failure in it.
    fn render_start(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (l, t) = (&self.settings.layout, &self.settings.theme);
        let texts = &self.settings.start;
        let (hint, body) = match &self.shown {
            Shown::Failed(failure) => (
                &texts.not_started,
                self.render_failure(failure, cx).into_any_element(),
            ),
            Shown::Opening | Shown::App(_) => (
                &texts.opening,
                composer::empty_chat(self.settings).into_any_element(),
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
        if let Shown::App(app) = &self.shown {
            return app.clone().into_any_element();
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
