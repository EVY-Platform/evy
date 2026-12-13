//! Debug panel, cmd-D or the header button, on the right (the layout's debug panel width until I
//! drag its divider): Host, Runtime, Model, Peers ("Copy my host ID", "Add peer"), Store (counts,
//! per-origin cursors), Switch, a "Restart runtime" button, and the Log (the last lines up to the
//! log cap) as the last section of the same scroll. Renders every `HostSnapshot` field. Jargon is
//! fine here.

use std::collections::VecDeque;

use evy_host::api::{
    Command, HostSnapshot, LogLevel, LogLine, ModelState, PeerPathKind, PeerState, RuntimeState,
    SwitchStep,
};
use evy_host::record::now_ms;
use gpui::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::chrome::WindowChrome as _;
use crate::format::{clock, duration_ms, short_id, thousands, timestamp};
use crate::settings::{DebugPanelSettings, desktop};
use crate::theme::{mono_font, palette, space, text_sizes, theme};

fn settings() -> &'static DebugPanelSettings {
    &desktop().debug_panel
}

pub struct DebugPanel {
    commands: UnboundedSender<Command>,
    snapshot: HostSnapshot,
    log: VecDeque<LogLine>,
    scroll: ScrollHandle,
    peer_input: Entity<InputState>,
    peer_error: Option<SharedString>,
    copied: bool,
    _copied_reset: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl DebugPanel {
    pub fn new(
        commands: UnboundedSender<Command>,
        snapshot: HostSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let peer_input = cx.new(|cx| InputState::new(window, cx).placeholder("Peer host ID"));
        let subscriptions = vec![cx.subscribe_in(
            &peer_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => this.add_peer(window, cx),
                InputEvent::Change if this.peer_error.take().is_some() => cx.notify(),
                _ => {}
            },
        )];
        DebugPanel {
            commands,
            snapshot,
            log: VecDeque::with_capacity(settings().log_cap),
            scroll: ScrollHandle::new(),
            peer_input,
            peer_error: None,
            copied: false,
            _copied_reset: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn log_lines(&self) -> &VecDeque<LogLine> {
        &self.log
    }

    pub fn peer_error(&self) -> Option<SharedString> {
        self.peer_error.clone()
    }

    pub fn set_snapshot(&mut self, snapshot: HostSnapshot, cx: &mut Context<Self>) {
        self.snapshot = snapshot;
        cx.notify();
    }

    /// Append a log line (capped at the settings' log cap). The panel follows the tail if it was scrolled
    /// to the end; one that is closed or shorter than its window stays where it is.
    pub fn push_log(&mut self, line: LogLine, cx: &mut Context<Self>) {
        let max = self.scroll.max_offset().y;
        let following =
            max > Pixels::ZERO && -self.scroll.offset().y >= max - settings().follow_threshold;
        if self.log.len() == settings().log_cap {
            self.log.pop_front();
        }
        self.log.push_back(line);
        if following {
            self.scroll.scroll_to_bottom();
        }
        cx.notify();
    }

    fn add_peer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.peer_input.read(cx).value().trim().to_ascii_lowercase();
        if id.is_empty() {
            return;
        }
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            self.peer_error = Some("A host ID is 64 hex characters.".into());
        } else if id == self.snapshot.host_id {
            self.peer_error = Some("That's this host's own ID.".into());
        } else {
            let _ = self.commands.send(Command::AddPeer(id));
            self.peer_input
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.peer_error = None;
        }
        cx.notify();
    }

    fn copy_host_id(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.snapshot.host_id.clone()));
        self.copied = true;
        self._copied_reset = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(settings().copy_feedback)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.copied = false;
                cx.notify();
            });
        }));
        cx.notify();
    }

    // ---- sections -------------------------------------------------------------------------------

    fn host_section(&self, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let s = &self.snapshot;
        let active = match &s.active_turn {
            None => "none".to_string(),
            Some(t) => format!(
                "{} on {} · {}{}",
                short_id(&t.conversation_id),
                t.runtime,
                timestamp(t.started_at_ms, now),
                if t.cancelling { " · cancelling" } else { "" }
            ),
        };
        section(
            "Host",
            vec![
                kv("name", s.name.clone()),
                kv_mono("host id", s.host_id.clone()),
                kv_mono("data dir", s.data_dir.display().to_string()),
                kv("app version", s.app_version.clone()),
                kv("selected", s.selected_runtime.display_name()),
                kv("active turn", active),
            ],
        )
        .child(
            h_flex().pt(space().xs).child(
                Button::new("copy-host-id")
                    .small()
                    .label(if self.copied {
                        "Copied"
                    } else {
                        "Copy my host ID"
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.copy_host_id(cx))),
            ),
        )
        .into_any_element()
    }

    fn runtime_section(&self, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let r = &self.snapshot.runtime;
        let (state, color) = match &r.state {
            RuntimeState::Stopped => ("stopped".to_string(), palette().subtle_foreground),
            RuntimeState::Preparing { step } => (format!("preparing: {step}"), palette().yellow),
            RuntimeState::Starting => ("starting".into(), palette().yellow),
            RuntimeState::Ready => ("ready".into(), palette().green),
            RuntimeState::Busy => ("busy".into(), palette().accent),
            RuntimeState::Draining => ("draining".into(), palette().yellow),
            RuntimeState::Failed { error } => (format!("failed: {error}"), palette().red),
        };
        let mut rows = vec![
            kv("kind", r.kind.display_name()),
            kv_colored("state", state, color),
        ];
        match &r.description {
            Some(d) => {
                rows.push(kv_mono("image", or_dash(&d.image)));
                rows.push(kv_mono("container", or_dash(&d.container)));
                rows.push(kv_mono("session cwd", or_dash(&d.session_cwd)));
                let pinned = d
                    .versions
                    .iter()
                    .map(|(k, v)| format!("{k} {v}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                rows.push(kv("pinned", or_dash(&pinned)));
            }
            None => rows.push(kv("image", "—")),
        }
        match &r.agent {
            Some(a) => {
                rows.push(kv("agent", format!("{} {}", a.name, a.version)));
                rows.push(kv("protocol", format!("v{}", a.protocol_version)));
                // Pretty-printed (`{:#}`), so it wraps at line ends instead of mid-token.
                rows.push(kv_mono("capabilities", format!("{:#}", a.capabilities)));
            }
            None => rows.push(kv("agent", "—")),
        }
        rows.push(kv_mono(
            "session",
            r.session_id.clone().unwrap_or_else(|| "—".into()),
        ));
        let context = match (r.context_used, r.context_size) {
            (Some(used), Some(size)) => format!("{} / {}", thousands(used), thousands(size)),
            (Some(used), None) => thousands(used),
            (None, Some(size)) => format!("— / {}", thousands(size)),
            (None, None) => "—".into(),
        };
        rows.push(kv("context", context));
        rows.push(kv(
            "last turn",
            r.last_turn_ms
                .map(duration_ms)
                .unwrap_or_else(|| "—".into()),
        ));
        rows.push(kv("restarts", r.restart_count.to_string()));
        rows.push(kv(
            "started",
            r.started_at_ms
                .map(|t| timestamp(t, now))
                .unwrap_or_else(|| "—".into()),
        ));
        section("Runtime", rows)
            .child(
                h_flex().pt(space().xs).child(
                    Button::new("restart-runtime")
                        .small()
                        .label("Restart runtime")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let _ = this.commands.send(Command::RestartRuntime);
                            cx.notify();
                        })),
                ),
            )
            .into_any_element()
    }

    fn model_section(&self) -> AnyElement {
        let m = &self.snapshot.model;
        let (state, color) = match &m.state {
            ModelState::Checking => ("checking".to_string(), palette().yellow),
            ModelState::Starting => ("starting".into(), palette().yellow),
            ModelState::Pulling {
                status,
                completed,
                total,
            } => {
                let progress = match (completed, total) {
                    (Some(done), Some(total)) if *total > 0 => {
                        format!(" {}%", done.saturating_mul(100) / total)
                    }
                    _ => String::new(),
                };
                (format!("pulling: {status}{progress}"), palette().yellow)
            }
            ModelState::Ready => ("ready".into(), palette().green),
            ModelState::Failed(e) => (format!("failed: {e}"), palette().red),
        };
        section(
            "Model",
            vec![
                kv_mono("endpoint", m.endpoint.clone()),
                kv_colored("state", state, color),
                kv(
                    "managed",
                    if m.managed {
                        "yes (started by EVY)"
                    } else {
                        "no"
                    },
                ),
                kv("version", m.version.clone().unwrap_or_else(|| "—".into())),
                kv_mono("model", m.model.clone()),
                kv("loaded", if m.loaded { "yes" } else { "no" }),
                kv("runner", m.runner.clone().unwrap_or_else(|| "—".into())),
                kv(
                    "context",
                    m.context_length
                        .map(thousands)
                        .unwrap_or_else(|| "—".into()),
                ),
            ],
        )
        .into_any_element()
    }

    fn peers_section(&self, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let peers = self.snapshot.peers.iter().map(|p| {
            let (state, color) = match p.state {
                PeerState::Connected => ("connected", palette().green),
                PeerState::Connecting => ("connecting", palette().yellow),
                PeerState::Disconnected => ("disconnected", palette().subtle_foreground),
            };
            let path = p
                .path
                .as_ref()
                .map(|path| {
                    let kind = match path.kind {
                        PeerPathKind::Direct => "direct",
                        PeerPathKind::Relay => "relay",
                    };
                    format!("{kind} {}", path.addr)
                })
                .unwrap_or_else(|| "—".into());
            let id = p.id.clone();
            v_flex()
                .gap(space().xxs)
                .p(space().md)
                .rounded(settings().peer_card_radius)
                .border(theme().border_width)
                .border_color(palette().border)
                .child(
                    h_flex()
                        .gap(space().md)
                        .child(
                            div()
                                .flex_none()
                                .size(theme().status_dot)
                                .rounded_full()
                                .bg(color),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(palette().foreground)
                                .font_weight(FontWeight::MEDIUM)
                                .child(
                                    p.name
                                        .clone()
                                        .unwrap_or_else(|| short_id(&p.id).to_string()),
                                ),
                        )
                        .child(
                            Button::new(SharedString::from(format!("remove-peer-{}", p.id)))
                                .ghost()
                                .xsmall()
                                .label("Remove")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let _ = this.commands.send(Command::RemovePeer(id.clone()));
                                    cx.notify();
                                })),
                        ),
                )
                .child(kv_mono("id", p.id.clone()))
                .child(kv_colored("state", state, color))
                .child(kv_mono("path", path))
                .child(kv(
                    "last sync",
                    p.last_sync_ms
                        .map(|t| timestamp(t, now))
                        .unwrap_or_else(|| "—".into()),
                ))
                .child(kv(
                    "records",
                    format!(
                        "{} sent · {} received",
                        thousands(p.records_sent),
                        thousands(p.records_received)
                    ),
                ))
                .when_some(p.last_error.clone(), |el, e| {
                    el.child(kv_colored("last error", e, palette().red))
                })
                .into_any_element()
        });
        let add =
            v_flex()
                .gap(space().xs)
                .pt(space().xs)
                .child(
                    h_flex()
                        .gap(space().md)
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.peer_input)
                                    .id("add-peer-input")
                                    .small()
                                    .font_family(mono_font()),
                            ),
                        )
                        .child(Button::new("add-peer").small().label("Add peer").on_click(
                            cx.listener(|this, _, window, cx| this.add_peer(window, cx)),
                        )),
                )
                .when_some(self.peer_error.clone(), |el, e| {
                    el.child(div().text_color(palette().red).child(e))
                });
        let mut body = v_flex().gap(space().md);
        if self.snapshot.peers.is_empty() {
            body = body.child(
                div()
                    .text_color(palette().subtle_foreground)
                    .child("No peers. Add another host's ID to sync with it."),
            );
        }
        section_with("Peers", body.children(peers).child(add)).into_any_element()
    }

    fn store_section(&self) -> AnyElement {
        let s = &self.snapshot;
        let mut rows = vec![
            kv("conversations", thousands(s.counts.conversations)),
            kv("turns", thousands(s.counts.turns)),
            kv("records", thousands(s.counts.records)),
            kv("runtime sessions", thousands(s.counts.runtime_sessions)),
        ];
        if s.cursors.is_empty() {
            rows.push(kv("cursors", "—"));
        }
        for (origin, seq) in &s.cursors {
            let who = if *origin == s.host_id {
                "me".to_string()
            } else {
                s.peers
                    .iter()
                    .find(|p| p.id == *origin)
                    .and_then(|p| p.name.clone())
                    .unwrap_or_else(|| "peer".into())
            };
            rows.push(kv_mono(
                format!("cursor {}", short_id(origin)),
                format!("{} ({who})", thousands(*seq)),
            ));
        }
        section("Store", rows).into_any_element()
    }

    fn switch_section(&self, now: i64) -> AnyElement {
        let rows = match &self.snapshot.switch {
            None => vec![kv("switch", "none")],
            Some(sw) => {
                let step = match sw.step {
                    SwitchStep::Prepare => "prepare",
                    SwitchStep::Drain => "drain",
                    SwitchStep::Start => "start",
                    SwitchStep::Commit => "commit",
                    SwitchStep::RollBack => "roll back",
                };
                let mut rows = vec![
                    kv("from → to", format!("{} → {}", sw.from, sw.to)),
                    kv("step", step),
                    kv("started", timestamp(sw.started_at_ms, now)),
                ];
                rows.push(match &sw.error {
                    Some(e) => kv_colored("error", e.clone(), palette().red),
                    None => kv("error", "—"),
                });
                rows
            }
        };
        section("Switch", rows).into_any_element()
    }

    fn log_section(&self) -> impl IntoElement {
        let title = h_flex()
            .justify_between()
            .child(section_title("Log"))
            .child(
                div()
                    .text_color(palette().subtle_foreground)
                    .child(format!("{} lines", self.log.len())),
            );
        let lines = v_flex()
            .font_family(mono_font())
            .text_size(text_sizes().mono)
            .line_height(settings().log.line_height)
            .text_color(palette().secondary_foreground)
            .when(self.log.is_empty(), |el| {
                el.child(
                    div()
                        .text_color(palette().subtle_foreground)
                        .child("No log lines yet."),
                )
            })
            .children(self.log.iter().map(|l| {
                let level = match l.level {
                    LogLevel::Debug => palette().subtle_foreground,
                    LogLevel::Info => palette().muted_foreground,
                    LogLevel::Warn => palette().yellow,
                    LogLevel::Error => palette().red,
                };
                h_flex()
                    .items_start()
                    .gap(space().md)
                    .child(
                        div()
                            .flex_none()
                            .text_color(palette().subtle_foreground)
                            .child(clock(l.ts_ms)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(settings().log.level_width)
                            .text_color(level)
                            .child(l.level.as_str()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(format!("{}: {}", l.source, l.message)),
                    )
            }));
        v_flex()
            .px(space().xl)
            .py(space().lg)
            .gap(space().md)
            .child(title)
            .child(lines)
    }
}

impl Render for DebugPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_ms();
        v_flex()
            .id("debug-panel")
            .test_support()
            .size_full()
            .bg(palette().panel)
            .text_size(text_sizes().xs)
            .child(
                h_flex()
                    .id("debug-titlebar")
                    .test_support()
                    .titlebar_strip(window, cx)
                    .px(space().xl)
                    .justify_between()
                    .border_b(theme().border_width)
                    .border_color(palette().border)
                    .child(
                        div()
                            .block_mouse_except_scroll()
                            .text_size(text_sizes().sm)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette().foreground)
                            .child("Debug"),
                    )
                    .child(
                        div()
                            .block_mouse_except_scroll()
                            .text_color(palette().subtle_foreground)
                            .child(desktop().shortcut_hints.toggle_debug_panel.as_str()),
                    ),
            )
            .child(
                v_flex()
                    .id("debug-sections")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(self.host_section(now, cx))
                    .child(self.runtime_section(now, cx))
                    .child(self.model_section())
                    .child(self.peers_section(now, cx))
                    .child(self.store_section())
                    .child(self.switch_section(now))
                    .child(self.log_section()),
            )
    }
}

// ---- building blocks ------------------------------------------------------------------------------

fn or_dash(s: &str) -> String {
    if s.is_empty() {
        "—".into()
    } else {
        s.to_string()
    }
}

fn section_title(title: &'static str) -> impl IntoElement {
    div()
        .text_size(text_sizes().xs)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette().muted_foreground)
        .child(title.to_uppercase())
}

fn section_with(title: &'static str, body: impl IntoElement) -> gpui::Div {
    v_flex()
        .px(space().xl)
        .py(space().lg)
        .gap(space().md)
        .border_b(theme().border_width)
        .border_color(palette().border)
        .child(section_title(title))
        .child(body)
}

fn section(title: &'static str, rows: Vec<gpui::Div>) -> gpui::Div {
    section_with(title, v_flex().gap(space().xs).children(rows))
}

fn kv_base(key: impl Into<SharedString>, value: gpui::Div) -> gpui::Div {
    h_flex()
        .items_start()
        .line_height(settings().field.line_height)
        .gap(space().lg)
        .child(
            div()
                .flex_none()
                .w(settings().field.key_width)
                .text_color(palette().subtle_foreground)
                .child(key.into()),
        )
        .child(value.flex_1().min_w_0())
}

fn kv(key: impl Into<SharedString>, value: impl Into<SharedString>) -> gpui::Div {
    kv_base(
        key,
        div()
            .text_color(palette().secondary_foreground)
            .child(value.into()),
    )
}

fn kv_colored(
    key: impl Into<SharedString>,
    value: impl Into<SharedString>,
    color: Hsla,
) -> gpui::Div {
    kv_base(key, div().text_color(color).child(value.into()))
}

fn kv_mono(key: impl Into<SharedString>, value: impl Into<SharedString>) -> gpui::Div {
    kv_base(
        key,
        div()
            .font_family(mono_font())
            .text_size(text_sizes().mono)
            .text_color(palette().secondary_foreground)
            .child(value.into()),
    )
}
