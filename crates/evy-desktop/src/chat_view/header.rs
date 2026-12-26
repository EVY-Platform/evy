//! The chat's header: title, status line, runtime switcher and the panel toggles.

use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use evy_host::api::{ClassifierStatus, Command, ModelState, OtherModel, RuntimeState, SwitchStep};
use gpui::{
    App, ClickEvent, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{h_flex, v_flex};

use super::notices::debug_hint;
use super::{ChatView, EngineLink};
use crate::actions::ToggleDebugPanel;
use crate::chrome::WindowChrome as _;
use crate::format::thousands;
use crate::settings::ThemeSettings;

impl ChatView {
    pub fn status_line(&self) -> SharedString {
        if self.engine == EngineLink::Closing {
            return "Closing…".into();
        }
        if self.engine == EngineLink::Gone {
            return "EVY closed".into();
        }
        let s = &self.snapshot;
        if let Some(switch) = &s.switch {
            let to = switch.to;
            let text = match (&switch.error, switch.step) {
                (Some(error), _) => {
                    format!("Couldn't switch to {to}: {error}. Still on {}", switch.from)
                }
                (None, SwitchStep::Prepare) => match &s.runtime.state {
                    RuntimeState::Preparing { step } => format!("Preparing {to}: {step}"),
                    _ => format!("Preparing {to}…"),
                },
                (None, SwitchStep::Drain) => {
                    format!("Switching to {to} after this reply…")
                }
                (None, SwitchStep::Start | SwitchStep::Commit) => format!("Switching to {to}…"),
                (None, SwitchStep::RollBack) => {
                    format!("Couldn't switch to {to}. Going back to {}…", switch.from)
                }
            };
            return text.into();
        }
        let runtime = s.runtime.kind;
        let text = match &s.runtime.state {
            RuntimeState::Stopped => format!("{runtime} is stopped"),
            RuntimeState::Preparing { step } => format!("Preparing {runtime}: {step}"),
            RuntimeState::Starting => format!("Starting {runtime}…"),
            RuntimeState::Ready | RuntimeState::Busy => match &s.model.state {
                ModelState::Ready | ModelState::Checking => {
                    let model = match &s.runtime.other_model {
                        Some(other) => other_model(runtime, other),
                        None => s.model.model.clone(),
                    };
                    if s.active_turn.as_ref().is_some_and(|turn| turn.scheduled) {
                        format!("Running scheduled prompt · {model}")
                    } else if matches!(s.runtime.state, RuntimeState::Busy) {
                        format!("Replying · {model}")
                    } else {
                        format!("Ready · {model}")
                    }
                }
                ModelState::Installing { step } => format!("Installing Ollama · {step}"),
                ModelState::Updating { step } => format!("Updating Ollama · {step}"),
                ModelState::Starting => "Starting the local model…".into(),
                ModelState::Pulling {
                    completed: Some(done),
                    total: Some(total),
                    ..
                } if *total > 0 => format!(
                    "Downloading {}: {}%",
                    s.model.model,
                    done.saturating_mul(100) / total
                ),
                ModelState::Pulling { .. } => format!("Downloading {}…", s.model.model),
                ModelState::Failed(e) => e.clone(),
            },
            RuntimeState::Draining => "Finishing the current reply…".into(),
            RuntimeState::Failed { error } => format!("{runtime} stopped: {error}"),
        };
        let text = match (&s.runtime.state, &s.classifier) {
            (RuntimeState::Ready | RuntimeState::Busy, ClassifierStatus::Failed(reason)) => {
                format!("EVY can’t check steps, so no task can use a tool: {reason}")
            }
            _ => text,
        };
        text.into()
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
        match &s.switch {
            Some(sw) if sw.error.is_some() => return t.palette.red,
            // The status line says "Preparing/Switching to …": not ready, whatever the old
            // runtime's state.
            Some(_) => return t.palette.yellow,
            None => {}
        }
        match &s.runtime.state {
            RuntimeState::Ready | RuntimeState::Busy
                if matches!(s.classifier, ClassifierStatus::Failed(_)) =>
            {
                t.palette.red
            }
            RuntimeState::Ready => match s.model.state {
                ModelState::Failed(_) => t.palette.red,
                ModelState::Ready | ModelState::Checking => t.palette.green,
                _ => t.palette.yellow,
            },
            RuntimeState::Busy => t.palette.accent,
            RuntimeState::Failed { .. } => t.palette.red,
            RuntimeState::Stopped => t.palette.subtle_foreground,
            _ => t.palette.yellow,
        }
    }

    fn switch_runtime(&mut self, kind: RuntimeKind, cx: &mut Context<Self>) {
        if self.switcher_locked() || self.snapshot.selected_runtime == kind {
            return;
        }
        self.commands.tell(Command::SwitchRuntime(kind));
        cx.notify();
    }

    fn switcher_locked(&self) -> bool {
        self.engine == EngineLink::Closing
            || self
                .snapshot
                .switch
                .as_ref()
                .is_some_and(|s| s.error.is_none())
    }

    /// Which runtime the switcher paints as current. During a rollback that has not
    /// published its error yet, that is the one EVY is going back to.
    fn switcher_shown(&self) -> RuntimeKind {
        match self.snapshot.switch.as_ref() {
            Some(switch) if switch.error.is_none() && switch.step == SwitchStep::RollBack => {
                switch.from
            }
            Some(switch) if switch.error.is_none() => switch.to,
            _ => self.snapshot.selected_runtime,
        }
    }

    fn render_switcher(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.switcher_shown();
        let locked = self.switcher_locked();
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
                        el.text_color(t.palette.muted_foreground)
                            .when(!locked, |el| {
                                el.cursor_pointer()
                                    .hover(|s| s.text_color(t.palette.secondary_foreground))
                            })
                    })
                    .aria_selected(selected)
                    .on_click(cx.listener(move |this, _, _, cx| this.switch_runtime(kind, cx)))
                    .child(kind.display_name())
                    .test_support()
            }))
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
                            .id("status-line")
                            .gap(t.spacing.md)
                            .min_w_0()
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
                            ),
                    ),
            )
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
