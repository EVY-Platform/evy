//! Debug panel, cmd-D or the header button, 380 px on the right: Host, Runtime, Model, Peers
//! ("Copy my host ID", "Add peer"), Store (counts, per-origin cursors), Switch, a "Restart runtime"
//! button, and a scrolling Log (last 500 lines, auto-follow). Renders every `HostSnapshot` field.
//! Jargon is fine here.

use std::collections::VecDeque;
use std::time::Duration;

use evy_host::api::{
    Command, HostSnapshot, LogLevel, LogLine, ModelState, PeerPathKind, PeerState, RuntimeState,
    SwitchStep,
};
use evy_host::record::now_ms;
use gpui::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px,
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

use crate::HEADER_HEIGHT;
use crate::chrome::WindowChrome as _;
use crate::format::{clock, duration_ms, short_id, thousands, timestamp};
use crate::theme::{MONO_FONT, TEXT_MONO, TEXT_SM, TEXT_XS, c, palette};

pub const DEBUG_PANEL_WIDTH: f32 = 380.;
/// Log lines kept in memory and shown.
pub const LOG_CAP: usize = 500;

pub struct DebugPanel {
    commands: UnboundedSender<Command>,
    snapshot: HostSnapshot,
    log: VecDeque<LogLine>,
    log_scroll: ScrollHandle,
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
            log: VecDeque::with_capacity(LOG_CAP),
            log_scroll: ScrollHandle::new(),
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

    /// Append a log line (capped at [`LOG_CAP`]); follows the tail if it was showing it.
    pub fn push_log(&mut self, line: LogLine, cx: &mut Context<Self>) {
        let offset = self.log_scroll.offset();
        let max = self.log_scroll.max_offset();
        let following = -offset.y >= max.y - px(24.);
        if self.log.len() == LOG_CAP {
            self.log.pop_front();
        }
        self.log.push_back(line);
        if following {
            self.log_scroll.scroll_to_bottom();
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
                .timer(Duration::from_millis(1500))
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
            h_flex().pt_1().child(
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
            RuntimeState::Stopped => ("stopped".to_string(), palette::SUBTLE_FG),
            RuntimeState::Preparing { step } => (format!("preparing: {step}"), palette::YELLOW),
            RuntimeState::Starting => ("starting".into(), palette::YELLOW),
            RuntimeState::Ready => ("ready".into(), palette::GREEN),
            RuntimeState::Busy => ("busy".into(), palette::ACCENT),
            RuntimeState::Draining => ("draining".into(), palette::YELLOW),
            RuntimeState::Failed { error } => (format!("failed: {error}"), palette::RED),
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
                h_flex().pt_1().child(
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
            ModelState::Checking => ("checking".to_string(), palette::YELLOW),
            ModelState::Starting => ("starting".into(), palette::YELLOW),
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
                (format!("pulling: {status}{progress}"), palette::YELLOW)
            }
            ModelState::Ready => ("ready".into(), palette::GREEN),
            ModelState::Failed(e) => (format!("failed: {e}"), palette::RED),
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
                PeerState::Connected => ("connected", palette::GREEN),
                PeerState::Connecting => ("connecting", palette::YELLOW),
                PeerState::Disconnected => ("disconnected", palette::SUBTLE_FG),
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
                .gap_0p5()
                .p_2()
                .rounded(px(6.))
                .border_1()
                .border_color(c(palette::BORDER))
                .child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_none().size(px(6.)).rounded_full().bg(c(color)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(c(palette::FG))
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
                    el.child(kv_colored("last error", e, palette::RED))
                })
                .into_any_element()
        });
        let add =
            v_flex()
                .gap_1()
                .pt_1()
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.peer_input)
                                    .id("add-peer-input")
                                    .small()
                                    .font_family(MONO_FONT),
                            ),
                        )
                        .child(Button::new("add-peer").small().label("Add peer").on_click(
                            cx.listener(|this, _, window, cx| this.add_peer(window, cx)),
                        )),
                )
                .when_some(self.peer_error.clone(), |el, e| {
                    el.child(div().text_color(c(palette::RED)).child(e))
                });
        let mut body = v_flex().gap_2();
        if self.snapshot.peers.is_empty() {
            body = body.child(
                div()
                    .text_color(c(palette::SUBTLE_FG))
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
                    Some(e) => kv_colored("error", e.clone(), palette::RED),
                    None => kv("error", "—"),
                });
                rows
            }
        };
        section("Switch", rows).into_any_element()
    }

    fn render_log(&self) -> impl IntoElement {
        v_flex()
            .flex_none()
            .h(px(260.))
            .border_t_1()
            .border_color(c(palette::BORDER))
            .child(
                h_flex()
                    .px_4()
                    .py_2()
                    .justify_between()
                    .child(section_title("Log"))
                    .child(
                        div()
                            .text_color(c(palette::SUBTLE_FG))
                            .child(format!("{} lines", self.log.len())),
                    ),
            )
            .child(
                div()
                    .id("debug-log")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.log_scroll)
                    .px_4()
                    .pb_2()
                    .font_family(MONO_FONT)
                    .text_size(px(TEXT_MONO))
                    .line_height(px(17.))
                    .when(self.log.is_empty(), |el| {
                        el.child(
                            div()
                                .text_color(c(palette::SUBTLE_FG))
                                .child("No log lines yet."),
                        )
                    })
                    .children(self.log.iter().map(|l| {
                        let level = match l.level {
                            LogLevel::Debug => palette::SUBTLE_FG,
                            LogLevel::Info => palette::MUTED_FG,
                            LogLevel::Warn => palette::YELLOW,
                            LogLevel::Error => palette::RED,
                        };
                        div().text_color(c(palette::SECONDARY_FG)).child(
                            h_flex()
                                .items_start()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(c(palette::SUBTLE_FG))
                                        .child(clock(l.ts_ms)),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .w(px(36.))
                                        .text_color(c(level))
                                        .child(l.level.as_str()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(format!("{}: {}", l.source, l.message)),
                                ),
                        )
                    })),
            )
    }
}

impl Render for DebugPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_ms();
        v_flex()
            .id("debug-panel")
            .w(px(DEBUG_PANEL_WIDTH))
            .flex_none()
            .h_full()
            .bg(c(palette::PANEL))
            .border_l_1()
            .border_color(c(palette::BORDER))
            .text_size(px(TEXT_XS))
            .child(
                h_flex()
                    .id("debug-titlebar")
                    .test_support()
                    .titlebar_strip(window, cx)
                    .h(px(HEADER_HEIGHT))
                    .flex_none()
                    .px_4()
                    .justify_between()
                    .border_b_1()
                    .border_color(c(palette::BORDER))
                    .child(
                        div()
                            .block_mouse_except_scroll()
                            .text_size(px(TEXT_SM))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(palette::FG))
                            .child("Debug"),
                    )
                    .child(
                        div()
                            .block_mouse_except_scroll()
                            .text_color(c(palette::SUBTLE_FG))
                            .child("⌘D"),
                    ),
            )
            .child(
                v_flex()
                    .id("debug-sections")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(self.host_section(now, cx))
                    .child(self.runtime_section(now, cx))
                    .child(self.model_section())
                    .child(self.peers_section(now, cx))
                    .child(self.store_section())
                    .child(self.switch_section(now)),
            )
            .child(self.render_log())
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
        .text_size(px(TEXT_XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(c(palette::MUTED_FG))
        .child(title.to_uppercase())
}

fn section_with(title: &'static str, body: impl IntoElement) -> gpui::Div {
    v_flex()
        .px_4()
        .py_3()
        .gap_2()
        .border_b_1()
        .border_color(c(palette::BORDER))
        .child(section_title(title))
        .child(body)
}

fn section(title: &'static str, rows: Vec<gpui::Div>) -> gpui::Div {
    section_with(title, v_flex().gap_1().children(rows))
}

fn kv_base(key: impl Into<SharedString>, value: gpui::Div) -> gpui::Div {
    h_flex()
        .items_start()
        .line_height(px(18.))
        .gap_3()
        .child(
            div()
                .flex_none()
                .w(px(104.))
                .text_color(c(palette::SUBTLE_FG))
                .child(key.into()),
        )
        .child(value.flex_1().min_w_0())
}

fn kv(key: impl Into<SharedString>, value: impl Into<SharedString>) -> gpui::Div {
    kv_base(
        key,
        div()
            .text_color(c(palette::SECONDARY_FG))
            .child(value.into()),
    )
}

fn kv_colored(
    key: impl Into<SharedString>,
    value: impl Into<SharedString>,
    color: u32,
) -> gpui::Div {
    kv_base(key, div().text_color(c(color)).child(value.into()))
}

fn kv_mono(key: impl Into<SharedString>, value: impl Into<SharedString>) -> gpui::Div {
    kv_base(
        key,
        div()
            .font_family(MONO_FONT)
            .text_size(px(TEXT_MONO))
            .text_color(c(palette::SECONDARY_FG))
            .child(value.into()),
    )
}
