//! The chat's header: title, status line, runtime switcher and the panel toggles.

use evy_contracts::messages::{EvyMessage, STOP_FIX};
use evy_contracts::parts::{Blocked, REPAIR_TEXT, progress, troubles};
use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use evy_host::api::model::ModelState;
use evy_host::api::{Command, OtherModel, RuntimeState, SwitchStatus, SwitchStep};
use gpui::{
    AnyView, App, ClickEvent, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};

use super::notices::{CLOSING, debug_hint};
use super::{ChatView, EngineLink};
use crate::actions::ToggleDebugPanel;
use crate::chrome::WindowChrome as _;
use crate::composer::content_max_width;
use crate::format::{capitalized, thousands};
use crate::settings::{DesktopSettings, ThemeSettings};

impl ChatView {
    pub fn status_line(&self) -> SharedString {
        if self.engine == EngineLink::Closing {
            return "Closing…".into();
        }
        if self.engine == EngineLink::Gone {
            return "EVY closed".into();
        }
        let s = &self.snapshot;
        if let Some(step) = self.installing() {
            return capitalized(step).into();
        }
        if let Some(switch) = s.switch.as_ref().filter(|switch| switch.error.is_none()) {
            let to = switch.to;
            let text = match switch.step {
                SwitchStep::Prepare => match &s.runtime.state {
                    RuntimeState::Preparing { step } => format!("Preparing {to}: {step}"),
                    _ => format!("Preparing {to}…"),
                },
                SwitchStep::Drain => format!("Switching to {to} after this reply…"),
                SwitchStep::Start | SwitchStep::Commit => format!("Switching to {to}…"),
                SwitchStep::RollBack => {
                    format!("Couldn't switch to {to}. Going back to {}…", switch.from)
                }
            };
            return text.into();
        }
        if let Some((_, doing)) = self.fix_in_hand() {
            return doing.lines().collect::<Vec<_>>().join(" · ").into();
        }
        match &s.blocked {
            Some(Blocked::Failed { parts }) => return troubles(parts).into(),
            Some(Blocked::GettingReady { .. }) => return progress(&s.parts).into(),
            _ => {}
        }
        if let Some((switch, error)) =
            (s.switch.as_ref()).and_then(|switch| Some((switch, switch.error.as_ref()?)))
        {
            let SwitchStatus { from, to, .. } = switch;
            return format!("Couldn't switch to {to}: {error}. Still on {from}").into();
        }
        self.working_line().into()
    }

    /// The message of the fix that EVY is at, in whichever chat, and what it does.
    fn fix_in_hand(&self) -> Option<(&EvyMessage, &str)> {
        let mut messages = self.snapshot.messages.iter();
        messages.find_map(|m| Some((m, m.fixing()?)))
    }

    /// What an installer does that no fix is at.
    fn installing(&self) -> Option<&str> {
        let installing = self.snapshot.installing.as_deref();
        installing.filter(|_| self.fix_in_hand().is_none())
    }

    /// Ends the fix or the install that the status line names.
    fn stop_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let (label, answer) = if self.installing().is_some() {
            (REPAIR_TEXT.fix.stop.clone(), Command::StopInstall)
        } else {
            let (message, _) = self.fix_in_hand()?;
            let stop = message.buttons.iter().find(|b| b.choice == STOP_FIX)?;
            let answer = Command::AnswerMessage {
                message: message.id.clone(),
                revision: message.revision,
                choice: stop.choice.clone(),
            };
            (stop.label.clone(), answer)
        };
        let button = (Button::new("stop-fix").xsmall())
            .label(label)
            .disabled(self.engine != EngineLink::Open)
            .on_click(cx.listener(move |this, _, _, _| this.commands.tell(answer.clone())));
        Some(button)
    }

    /// The status line while no part holds the work back.
    fn working_line(&self) -> String {
        let s = &self.snapshot;
        let runtime = s.runtime.kind;
        if let ModelState::Updating { step } = &s.model.state {
            return format!("Updating Ollama · {step}");
        }
        let model = || match &s.runtime.other_model {
            Some(other) => other_model(runtime, other),
            None => (s.runtime.model.as_ref())
                .map_or(&s.model.model, |agents| &agents.model)
                .clone(),
        };
        let scheduled = s.active_turn.as_ref().is_some_and(|turn| turn.scheduled);
        match &s.runtime.state {
            RuntimeState::Stopped => format!("{runtime} is stopped"),
            RuntimeState::Preparing { step } => format!("Preparing {runtime}: {step}"),
            RuntimeState::Starting => format!("Starting {runtime}…"),
            RuntimeState::Ready if self.is_paused() => format!("Paused · {}", model()),
            RuntimeState::Ready | RuntimeState::Busy if scheduled => {
                format!("Running scheduled prompt · {}", model())
            }
            RuntimeState::Busy => format!("Replying · {}", model()),
            RuntimeState::Ready => format!("Ready · {}", model()),
            RuntimeState::Draining => "Finishing the current reply…".into(),
            RuntimeState::Failed { error } => format!("{runtime} stopped: {error}"),
        }
    }

    fn status_color(&self) -> Hsla {
        let t = &self.settings.theme;
        let s = &self.snapshot;
        if self.engine == EngineLink::Closing {
            return t.palette.yellow;
        }
        if self.engine == EngineLink::Gone {
            return t.palette.subtle_foreground;
        }
        // The status line says "Preparing/Switching to …": not ready, whatever the old runtime's state.
        if s.switch.as_ref().is_some_and(|sw| sw.error.is_none()) {
            return t.palette.yellow;
        }
        if self.fix_in_hand().is_some() {
            return t.palette.yellow;
        }
        match &s.blocked {
            Some(Blocked::Failed { .. }) => return t.palette.red,
            Some(_) => return t.palette.yellow,
            None => {}
        }
        if s.switch.is_some() {
            return t.palette.red;
        }
        match &s.runtime.state {
            RuntimeState::Ready if self.is_paused() => t.palette.yellow,
            RuntimeState::Ready => t.palette.green,
            RuntimeState::Busy => t.palette.accent,
            RuntimeState::Failed { .. } => t.palette.red,
            RuntimeState::Stopped => t.palette.subtle_foreground,
            _ => t.palette.yellow,
        }
    }

    fn switch_runtime(&mut self, kind: RuntimeKind, cx: &mut Context<Self>) {
        // While another agent stands in for it, a click on my own has EVY try it again.
        let s = &self.snapshot;
        let nothing_to_do = s.selected_runtime == kind && s.standing_in.is_none();
        if self.switcher_locked().is_some() || nothing_to_do {
            return;
        }
        self.commands.tell(Command::SwitchRuntime(kind));
        cx.notify();
    }

    /// Why I cannot switch now, which the switcher says while it is locked.
    fn switcher_locked(&self) -> Option<SharedString> {
        if self.engine == EngineLink::Closing {
            return Some(CLOSING.into());
        }
        self.snapshot.no_switch.clone().map(SharedString::from)
    }

    /// Which runtime the switcher paints as current: my choice, or the one I am switching to. During a
    /// rollback that has not published its error yet, that is the one EVY is going back to.
    fn switcher_shown(&self) -> RuntimeKind {
        match self.snapshot.switch.as_ref() {
            Some(switch) if switch.keeps_choice => self.snapshot.selected_runtime,
            Some(switch) if switch.error.is_none() && switch.step == SwitchStep::RollBack => {
                switch.from
            }
            Some(switch) if switch.error.is_none() => switch.to,
            _ => self.snapshot.selected_runtime,
        }
    }

    /// Which agent EVY runs on while the one I chose does not work.
    fn standing_in(&self) -> Option<impl IntoElement + use<>> {
        let t = &self.settings.theme;
        let status = (self.snapshot.standing_in.as_ref())?.status(self.snapshot.selected_runtime);
        let status = SharedString::from(status);
        let line = div()
            .id("standing-in")
            .min_w_0()
            .truncate()
            .text_size(t.text.small)
            .text_color(t.palette.yellow)
            .aria_label(status.clone())
            .child(status)
            .test_support();
        Some(line)
    }

    fn render_switcher(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.switcher_shown();
        let why = self.switcher_locked();
        let locked = why.is_some();
        let settings = self.settings;
        let t = &settings.theme;
        h_flex()
            .id("runtime-switcher")
            .block_mouse_except_scroll()
            .p(t.spacing.xs)
            .gap(t.spacing.xxs)
            .rounded(t.radii.medium)
            .bg(t.palette.panel)
            .border(t.border_width)
            .border_color(t.palette.border_strong)
            .children(RuntimeKind::ALL.into_iter().map(|kind| {
                let selected = kind == shown;
                div()
                    .id(SharedString::from(format!("runtime-{}", kind.as_str())))
                    .px(t.control.padding_x)
                    .h(settings.chat.switcher_segment_height)
                    .flex()
                    .items_center()
                    .rounded(t.radii.small)
                    .text_size(t.text.small)
                    .font_weight(FontWeight::MEDIUM)
                    .when(selected, |el| {
                        el.bg(t.palette.selected).text_color(t.palette.foreground)
                    })
                    .when(!selected, |el| {
                        el.when(locked, |el| el.text_color(t.palette.subtle_foreground))
                            .when(!locked, |el| {
                                el.cursor_pointer()
                                    .text_color(t.palette.muted_foreground)
                                    .hover(|s| s.text_color(t.palette.secondary_foreground))
                            })
                    })
                    .aria_selected(selected)
                    .on_click(cx.listener(move |this, _, _, cx| this.switch_runtime(kind, cx)))
                    .child(kind.display_name())
                    .test_support()
            }))
            .when_some(why, |el, why| {
                el.aria_label(why.clone())
                    .tooltip_show_delay(settings.chat.hint_delay)
                    .tooltip(hint("switcher-hint", move |_| why.clone(), settings))
            })
            .test_support()
    }

    pub(super) fn render_header(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = &self.settings.theme;
        h_flex()
            .id("chat-header")
            .test_support()
            .titlebar_strip(window, cx)
            .px(t.spacing.xl)
            .gap(t.spacing.lg)
            .border_b(t.border_width)
            .border_color(t.palette.border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(t.spacing.xxs)
                    .child(
                        div()
                            .truncate()
                            .text_size(t.text.normal)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.palette.foreground)
                            .child(self.title()),
                    )
                    .child(
                        h_flex()
                            .self_start()
                            .max_w_full()
                            .gap(t.spacing.md)
                            .child(
                                h_flex()
                                    .id("status-line")
                                    .block_mouse_except_scroll()
                                    .gap(t.spacing.md)
                                    .min_w_0()
                                    .cursor_pointer()
                                    .aria_label(self.status_line())
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_parts(cx)))
                                    .tooltip_show_delay(self.settings.chat.hint_delay)
                                    .tooltip(hint(
                                        "status-hint",
                                        {
                                            let chat = cx.entity();
                                            move |cx| chat.read(cx).status_line()
                                        },
                                        self.settings,
                                    ))
                                    .child(
                                        div()
                                            .flex_none()
                                            .size(t.status_dot)
                                            .rounded_full()
                                            .bg(self.status_color()),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(t.text.small)
                                            .text_color(t.palette.muted_foreground)
                                            .child(self.status_line()),
                                    )
                                    .test_support(),
                            )
                            .children(self.stop_button(cx)),
                    ),
            )
            .children(self.standing_in())
            .child(self.render_switcher(cx))
            .child(header_toggle(
                t,
                "toggle-permissions",
                self.permissions_open(),
                "Permissions",
                cx.listener(|this, _, _, cx| this.toggle_permissions(cx)),
            ))
            .child(header_toggle(
                t,
                "toggle-debug",
                self.debug_open,
                format!("Debug {}", debug_hint(self.settings)),
                |_, window, cx| window.dispatch_action(Box::new(ToggleDebugPanel), cx),
            ))
    }
}

/// Says which model the agent's profile names when EVY's settings name another. Each side has its
/// provider and context only where they differ.
fn other_model(runtime: RuntimeKind, other: &OtherModel) -> String {
    let OtherModel { agents, evys } = other;
    let named = |own: &ModelBinding, shows_address: bool| {
        let provider = (agents.provider != evys.provider).then(|| format!(" of {}", own.provider));
        let address = own.address.as_ref().filter(|_| shows_address);
        let context = own.context.filter(|_| agents.context != evys.context);
        [
            Some(own.model.clone()),
            provider,
            address.map(|address| format!(" at {address}")),
            context.map(|tokens| format!(" with {} tokens", thousands(tokens))),
        ]
        .into_iter()
        .flatten()
        .collect::<String>()
    };
    let name = runtime.display_name();
    let s = if name.ends_with('s') { "" } else { "s" };
    format!(
        "{name}'{s} profile uses {}. EVY's settings say {}",
        named(agents, true),
        named(evys, agents.address != evys.address)
    )
}

/// What stands by the pointer while it rests on an element: all of `text` as it is now, on as many lines
/// as it takes.
fn hint(
    id: &'static str,
    text: impl Fn(&App) -> SharedString + Clone + 'static,
    settings: &'static DesktopSettings,
) -> impl Fn(&mut Window, &mut App) -> AnyView {
    move |window, cx| {
        let text = text.clone();
        let line = move |_: &mut Window, cx: &mut App| {
            let text = text(cx);
            div()
                .id(id)
                .max_w(content_max_width(settings))
                .aria_label(text.clone())
                .child(text)
                .test_support()
        };
        Tooltip::element(line).build(window, cx)
    }
}

/// A header button that opens and closes a panel, painted as selected while it is open.
fn header_toggle(
    t: &'static ThemeSettings,
    id: &'static str,
    open: bool,
    label: impl Into<SharedString>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .block_mouse_except_scroll()
        .px(t.control.padding_x)
        .h(t.control.height)
        .flex()
        .items_center()
        .rounded(t.radii.medium)
        .border(t.border_width)
        .border_color(t.palette.border_strong)
        .text_size(t.text.small)
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .when(open, |el| {
            el.bg(t.palette.selected).text_color(t.palette.foreground)
        })
        .when(!open, |el| {
            el.bg(t.palette.panel)
                .text_color(t.palette.muted_foreground)
                .hover(|s| s.text_color(t.palette.secondary_foreground))
        })
        .on_click(on_click)
        .child(label.into())
        .test_support()
}
