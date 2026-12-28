//! Root layout: sidebar, a drag divider, chat, the debug or the Tools panel, and the engine pumps.
//!
//! Built from an [`EngineHandle`] (its fields are public channel ends, so tests fabricate one with
//! a fake engine). Driven only by `evy_host::api::Event`s, the `HostSnapshot` watch and replies to
//! history requests, each pumped independently: the event pump never waits for a read. On
//! `StoreChanged` and `TurnFinished` both the sidebar **and the open conversation** ask the engine
//! again; a streaming reply in progress stays below the saved turns.
//!
//! Quitting goes through [`AppView::begin_shutdown`], and the window refuses to close until it has
//! finished. GPUI's `on_app_quit` allows only 200 ms ([`gpui::SHUTDOWN_TIMEOUT`]), so a quit that
//! bypasses the window waits for the engine that long at most; the next start cleans up what is left.

use evy_contracts::messages::{EvyMessage, FIRST_START, SettingsPage};
use evy_host::api::{Command, Commands, Event, HostSnapshot};
use evy_host::engine::EngineHandle;
use gpui::{
    AppContext as _, Context, DragMoveEvent, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use tokio::sync::{mpsc, oneshot, watch};

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::input::Enter;

use crate::actions::{
    FitScreen, NewChat, Quit, ToggleDebugPanel, ToggleFullscreen, ToggleToolsPanel,
};
use crate::chat_view::{ChatEvent, ChatView};
use crate::debug_panel::DebugPanel;
use crate::gone;
use crate::settings::{DesktopSettings, LayoutSettings, PanelWidth, current, desktop};
use crate::sidebar::{Sidebar, SidebarEvent};
use crate::tools_panel::ToolsPanel;

/// A panel at the window's right edge. At most one is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SidePanel {
    Debug,
    Tools,
}

impl SidePanel {
    fn width(self, l: &LayoutSettings) -> PanelWidth {
        match self {
            SidePanel::Debug => l.debug_panel,
            SidePanel::Tools => l.tools_panel,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownState {
    Running,
    /// `Shutdown` sent; waiting for `done` (or the cap).
    Closing,
    /// `done` resolved (or the cap passed); `cx.quit()` was called and the window may close.
    Finished,
}

#[derive(Debug)]
pub struct AppView {
    settings: &'static DesktopSettings,
    commands: Commands,
    sidebar: Entity<Sidebar>,
    chat: Entity<ChatView>,
    debug: Entity<DebugPanel>,
    tools: Entity<ToolsPanel>,
    side_panel: Option<SidePanel>,
    /// The widths I chose by dragging. [`Self::panel_widths`] is what the window has room for.
    sidebar_width: f32,
    debug_width: f32,
    tools_width: f32,
    /// The message about all that EVY installs came.
    first_start_shown: bool,
    shutdown: ShutdownState,
    done: Option<oneshot::Receiver<()>>,
    focus_handle: FocusHandle,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// Waits for the engine to say that its shutdown finished. One that ended without saying so (it
/// panicked) cannot be waited for either, but what it left is only cleaned up at the next start.
async fn engine_stopped(done: oneshot::Receiver<()>) {
    if done.await.is_err() {
        eprintln!("evy: the engine ended before its shutdown finished");
    }
}

impl AppView {
    pub fn new(handle: EngineHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let EngineHandle {
            commands,
            events,
            snapshot,
            history,
            done,
        } = handle;
        let initial = snapshot.borrow().clone();

        let sidebar = cx.new(|cx| {
            let mut sidebar = Sidebar::new(
                history.clone(),
                initial.host_id.clone(),
                initial.name.clone(),
                cx,
            );
            sidebar.set_unsaved(&initial, cx);
            sidebar.set_asking(&initial, cx);
            sidebar
        });
        let chat =
            cx.new(|cx| ChatView::new(commands.clone(), history, initial.clone(), window, cx));
        let tools = cx.new(|cx| ToolsPanel::new(commands.clone(), &initial, cx));
        let debug = cx.new(|cx| DebugPanel::new(commands.clone(), initial, window, cx));

        let subscriptions = vec![
            cx.subscribe_in(
                &sidebar,
                window,
                |this, _, event: &SidebarEvent, window, cx| {
                    let id = match event {
                        SidebarEvent::NewChat => None,
                        SidebarEvent::Open(id) => Some(id.clone()),
                    };
                    this.chat.update(cx, |chat, cx| chat.open(id, window, cx));
                },
            ),
            cx.subscribe_in(
                &chat,
                window,
                |this, _, event: &ChatEvent, window, cx| match event {
                    ChatEvent::OpenChanged(id) => {
                        let id = id.clone();
                        this.sidebar.update(cx, |s, cx| s.set_selected(id, cx));
                        this.list_drafts(cx);
                    }
                    // A chat may have nothing but a draft now, or no draft any more.
                    ChatEvent::BoxKept { .. } | ChatEvent::Sent(_) | ChatEvent::Answered(_) => {
                        this.list_drafts(cx);
                    }
                    // The window's root keeps the drafts.
                    ChatEvent::BoxChanged => {}
                    ChatEvent::OpenSettings(page) => {
                        this.show_side_panel(Some(SidePanel::Tools), cx);
                        match page {
                            SettingsPage::Tools => {}
                            SettingsPage::Model => {
                                this.tools
                                    .update(cx, |tools, cx| tools.choose_model(window, cx));
                            }
                        }
                    }
                },
            ),
        ];

        let mut subscriptions = subscriptions;
        // A quit that bypasses the window (Dock menu, an Apple Event) still stops the engine, in
        // the time GPUI gives it; Cmd-Q and closing the window take the graceful path below.
        subscriptions.push(cx.on_app_quit(|this, _| {
            let mut stopping = None;
            if this.shutdown == ShutdownState::Running {
                this.shutdown = ShutdownState::Closing;
                this.commands.tell(Command::Shutdown);
                stopping = this.done.take();
            }
            async move {
                if let Some(done) = stopping {
                    engine_stopped(done).await;
                }
            }
        }));

        // Closing the window starts a graceful shutdown and is refused until it has finished.
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            this.update(cx, |this, cx| {
                this.begin_shutdown(cx);
                this.shutdown == ShutdownState::Finished
            })
            .unwrap_or(true)
        });

        let tasks = vec![
            Self::pump_events(events, window, cx),
            Self::pump_snapshots(snapshot, cx),
        ];

        let settings = current(cx);
        AppView {
            settings,
            commands,
            sidebar,
            chat,
            debug,
            tools,
            side_panel: None,
            sidebar_width: settings.layout.sidebar.width,
            debug_width: settings.layout.debug_panel.width,
            tools_width: settings.layout.tools_panel.width,
            first_start_shown: false,
            shutdown: ShutdownState::Running,
            done: Some(done),
            focus_handle: cx.focus_handle(),
            tasks,
            _subscriptions: subscriptions,
        }
    }

    /// The tokio → GPUI bridge: a foreground task awaits the engine's event channel and applies
    /// each event. It ends when the channel closes (the chat then stops waiting for an answer to a
    /// prompt in flight) or the view is dropped.
    fn pump_events(
        mut events: mpsc::UnboundedReceiver<Event>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            while let Some(first) = events.recv().await {
                // Apply whatever else is already queued in the same update (log bursts).
                let mut batch = vec![first];
                while let Ok(event) = events.try_recv() {
                    batch.push(event);
                }
                let applied = cx.update(|window, cx| {
                    this.update(cx, |view, cx| {
                        for event in batch {
                            view.apply_event(&event, window, cx);
                        }
                    })
                });
                // The window or the view is gone.
                if !matches!(applied, Ok(Ok(()))) {
                    return;
                }
            }
            // The engine is gone: a prompt in flight will never be answered.
            gone::update(&this, cx, |view, cx| {
                view.chat.update(cx, ChatView::engine_stopped);
            });
        })
    }

    fn pump_snapshots(
        mut snapshot: watch::Receiver<HostSnapshot>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn(async move |this, cx| {
            while snapshot.changed().await.is_ok() {
                let latest = snapshot.borrow_and_update().clone();
                if this
                    .update(cx, |view, cx| view.apply_snapshot(latest, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
    }

    /// Lists the chats that may have nothing but a draft.
    pub(crate) fn list_drafts(&mut self, cx: &mut Context<Self>) {
        let chats = self.chat.read(cx).drafted_chats(cx);
        self.sidebar.update(cx, |s, cx| s.set_drafts(chats, cx));
    }

    pub fn chat(&self) -> &Entity<ChatView> {
        &self.chat
    }

    pub fn sidebar(&self) -> &Entity<Sidebar> {
        &self.sidebar
    }

    pub fn debug_panel(&self) -> &Entity<DebugPanel> {
        &self.debug
    }

    pub fn debug_open(&self) -> bool {
        self.side_panel == Some(SidePanel::Debug)
    }

    pub fn tools_open(&self) -> bool {
        self.side_panel == Some(SidePanel::Tools)
    }

    pub fn shutdown_state(&self) -> ShutdownState {
        self.shutdown
    }

    /// Opens the chat of the message about all that EVY installs, as I would not look for it in the list:
    /// once, and not over what I do.
    fn show_first_start(
        &mut self,
        message: &EvyMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if message.subject != FIRST_START || std::mem::replace(&mut self.first_start_shown, true) {
            return;
        }
        if message.open && self.chat.read(cx).is_unused(cx) {
            let chat = Some(message.conversation_id.clone());
            self.chat.update(cx, |view, cx| view.open(chat, window, cx));
        }
    }

    pub fn apply_event(&mut self, event: &Event, window: &mut Window, cx: &mut Context<Self>) {
        if let Event::MessageChanged(message) = event {
            self.show_first_start(message, window, cx);
        }
        match event {
            Event::Log(line) => {
                let line = line.clone();
                self.debug.update(cx, |d, cx| d.push_log(line, cx));
            }
            Event::OpenPage(page) => cx.open_url(page.as_str()),
            // A message can start a chat of its own.
            Event::StoreChanged | Event::TurnFinished { .. } | Event::MessageChanged(_) => {
                self.sidebar.update(cx, Sidebar::reload);
                self.chat
                    .update(cx, |chat, cx| chat.apply_event(event, window, cx));
            }
            _ => self
                .chat
                .update(cx, |chat, cx| chat.apply_event(event, window, cx)),
        }
    }

    pub fn apply_snapshot(&mut self, snapshot: HostSnapshot, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |s, cx| {
            s.set_host(&snapshot.host_id, &snapshot.name, cx);
            s.set_unsaved(&snapshot, cx);
            s.set_asking(&snapshot, cx);
        });
        self.tools.update(cx, |t, cx| t.set_snapshot(&snapshot, cx));
        self.debug
            .update(cx, |d, cx| d.set_snapshot(snapshot.clone(), cx));
        self.chat
            .update(cx, |chat, cx| chat.set_snapshot(snapshot, cx));
    }

    pub fn set_debug_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.show_side_panel(open.then_some(SidePanel::Debug), cx);
    }

    fn show_side_panel(&mut self, panel: Option<SidePanel>, cx: &mut Context<Self>) {
        self.side_panel = panel;
        let (debug, tools) = (self.debug_open(), self.tools_open());
        self.chat
            .update(cx, |chat, cx| chat.set_debug_open(debug, cx));
        self.sidebar.update(cx, |s, cx| s.set_tools_open(tools, cx));
        self.tools.update(cx, ToolsPanel::cancel);
        cx.notify();
    }

    /// Send `Shutdown` once, show "Closing…", and quit when `done` resolves or after
    /// the settings' shutdown cap. Safe to call repeatedly.
    pub fn begin_shutdown(&mut self, cx: &mut Context<Self>) {
        if self.shutdown != ShutdownState::Running {
            return;
        }
        self.shutdown = ShutdownState::Closing;
        self.commands.tell(Command::Shutdown);
        self.chat.update(cx, ChatView::set_closing);
        self.sidebar.update(cx, Sidebar::set_closing);
        let done = self.done.take();
        let cap = cx.background_executor().timer(desktop().shutdown.cap);
        self.tasks.push(cx.spawn(async move |this, cx| {
            if let Some(done) = done {
                tokio::select! {
                    biased;
                    () = engine_stopped(done) => {}
                    () = cap => {}
                }
            }
            gone::update(&this, cx, |this, cx| {
                this.shutdown = ShutdownState::Finished;
                cx.notify();
                cx.quit();
            });
        }));
        cx.notify();
    }

    fn on_toggle_debug(&mut self, _: &ToggleDebugPanel, _: &mut Window, cx: &mut Context<Self>) {
        self.set_debug_open(!self.debug_open(), cx);
    }

    fn on_toggle_tools(&mut self, _: &ToggleToolsPanel, _: &mut Window, cx: &mut Context<Self>) {
        let open = !self.tools_open();
        self.show_side_panel(open.then_some(SidePanel::Tools), cx);
    }

    fn on_quit(&mut self, _: &Quit, _: &mut Window, cx: &mut Context<Self>) {
        self.begin_shutdown(cx);
    }

    fn on_toggle_fullscreen(
        &mut self,
        _: &ToggleFullscreen,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        window.toggle_fullscreen();
    }

    fn on_new_chat(&mut self, _: &NewChat, window: &mut Window, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, cx| chat.open(None, window, cx));
    }

    fn on_fit_screen(&mut self, _: &FitScreen, window: &mut Window, _: &mut Context<Self>) {
        if !window.is_fullscreen() {
            window.zoom_window();
        }
    }

    /// The sidebar's width and the one of the panel on the right, if one is open: the chosen
    /// widths, narrowed so the chat keeps the layout's minimum chat width where the window allows.
    /// The panel on the right gets its room first.
    fn panel_widths(&self, window: &Window) -> (f32, Option<(SidePanel, f32)>) {
        let l = &self.settings.layout;
        let divider = l.divider_width;
        let window_width = window.viewport_size().width.as_f32();
        let side = self.side_panel.map(|panel| {
            let room = window_width - l.sidebar.min_width - 2. * divider;
            let chosen = match panel {
                SidePanel::Debug => self.debug_width,
                SidePanel::Tools => self.tools_width,
            };
            (
                panel,
                clamp_panel(l, chosen, panel.width(l).min_width, room),
            )
        });
        let side_space = side.map_or(0., |(_, width)| width + divider);
        let room = window_width - divider - side_space;
        let sidebar = clamp_panel(l, self.sidebar_width, l.sidebar.min_width, room);
        (sidebar, side)
    }

    fn drag_sidebar(&mut self, pointer_x: f32, window: &Window) {
        // The sidebar starts at the window's left edge, so the divider's centre sits half a
        // divider past its width.
        self.sidebar_width = pointer_x - self.settings.layout.divider_width / 2.;
        // Keep only what fits, so dragging back responds at once.
        self.sidebar_width = self.panel_widths(window).0;
    }

    fn drag_side_panel(&mut self, pointer_x: f32, window: &Window) {
        let Some(panel) = self.side_panel else {
            return;
        };
        // The mirror image: the panel ends at the window's right edge. It stops where the chat
        // would get too narrow beside the sidebar as it is now.
        let l = &self.settings.layout;
        let window_width = window.viewport_size().width.as_f32();
        let (sidebar, _) = self.panel_widths(window);
        let room = window_width - sidebar - 2. * l.divider_width;
        let width = window_width - pointer_x - l.divider_width / 2.;
        let width = clamp_panel(l, width, panel.width(l).min_width, room);
        match panel {
            SidePanel::Debug => self.debug_width = width,
            SidePanel::Tools => self.tools_width = width,
        }
    }

    /// A drag handle between two columns. `drag` tells its drags from the other divider's.
    fn divider<T: 'static>(
        id: &'static str,
        drag: T,
        on_move: fn(&mut Self, f32, &Window),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<T> {
        let settings = current(cx);
        div()
            .id(id)
            .test_support()
            .occlude()
            .w(px(settings.layout.divider_width))
            .h_full()
            .flex_none()
            .cursor_col_resize()
            .flex()
            .justify_center()
            .on_drag(drag, |_: &T, _, _, cx| cx.new(|_| ResizeAffordance))
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<T>, window, cx| {
                    on_move(this, event.event.position.x.as_f32(), window);
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(settings.theme.border_width)
                    .h_full()
                    .bg(settings.theme.palette.border),
            )
    }
}

fn clamp_panel(l: &LayoutSettings, width: f32, min: f32, room: f32) -> f32 {
    width.clamp(min, (room - l.min_chat_width).max(min))
}

struct SidebarResize;

struct SidePanelResize;

struct ResizeAffordance;

impl Render for ResizeAffordance {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_0()
    }
}

impl Focusable for AppView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for AppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (sidebar_width, side_panel) = self.panel_widths(window);
        let palette = &self.settings.theme.palette;
        div()
            .id("app")
            .key_context("EvyApp")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_toggle_debug))
            .on_action(cx.listener(Self::on_toggle_tools))
            .on_action(cx.listener(Self::on_quit))
            .on_action(cx.listener(Self::on_toggle_fullscreen))
            .on_action(cx.listener(Self::on_fit_screen))
            .on_action(cx.listener(Self::on_new_chat))
            // Inputs submit on Enter by emitting `PressEnter` and propagating the action. Stop it
            // here, or the window falls back to typing "\n" into the input (visible when sending
            // is disabled and the draft is kept, or when the peer ID is refused).
            .on_action(|_: &Enter, _, _| {})
            .flex()
            .flex_row()
            .size_full()
            .bg(palette.background)
            .text_color(palette.foreground)
            .child(
                div()
                    .w(px(sidebar_width))
                    .flex_none()
                    .h_full()
                    .child(self.sidebar.clone()),
            )
            .child(Self::divider(
                "sidebar-divider",
                SidebarResize,
                Self::drag_sidebar,
                cx,
            ))
            .child(self.chat.clone())
            .when_some(side_panel, |el, (panel, width)| {
                let (divider, view) = match panel {
                    SidePanel::Debug => ("debug-divider", self.debug.clone().into_any_element()),
                    SidePanel::Tools => ("tools-divider", self.tools.clone().into_any_element()),
                };
                el.child(Self::divider(
                    divider,
                    SidePanelResize,
                    Self::drag_side_panel,
                    cx,
                ))
                .child(
                    div()
                        .w(px(width))
                        .flex_none()
                        .h_full()
                        .child(view),
                )
            })
    }
}
