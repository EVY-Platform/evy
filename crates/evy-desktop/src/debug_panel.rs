//! The debug panel shows the `HostSnapshot`, except the tools, which have their own panel, and
//! permissions, which appear as counts only: what a question would read or send and what a grant
//! covers stay in the chat's trusted views. Jargon is fine here.

use std::collections::{BTreeMap, VecDeque};

use evy_contracts::parts::{PartHealth, PartStatus};
use evy_contracts::record::short_id;
use evy_contracts::runtime_names::{Feature, Features, RuntimeKind};
use evy_host::api::model::ModelState;
use evy_host::api::{
    Command, Commands, HostSnapshot, PeerPathKind, PeerState, RuntimeState, ScheduleRank,
    SwitchStep,
};
use evy_host::fresh::now_ms;
use evy_host::host_rank::{Connectivity, NetworkInterface};
use evy_host::log::{LogLevel, LogLine};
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

use crate::format::{clock, duration_ms, thousands, timestamp};
use crate::gone;
use crate::panel;
use crate::settings::{AppAction, DesktopSettings, current};

#[derive(Debug)]
pub struct DebugPanel {
    settings: &'static DesktopSettings,
    commands: Commands,
    snapshot: HostSnapshot,
    log: VecDeque<LogLine>,
    scroll: ScrollHandle,
    peer_input: Entity<InputState>,
    peer_error: Option<SharedString>,
    /// The last command found no engine.
    engine_gone: bool,
    copied: bool,
    copied_reset: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl DebugPanel {
    pub fn new(
        commands: Commands,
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
        let settings = current(cx);
        DebugPanel {
            settings,
            commands,
            snapshot,
            log: VecDeque::with_capacity(settings.debug_panel.log_cap),
            scroll: ScrollHandle::new(),
            peer_input,
            peer_error: None,
            engine_gone: false,
            copied: false,
            copied_reset: None,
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
        let settings = &self.settings.debug_panel;
        let following =
            max > Pixels::ZERO && -self.scroll.offset().y >= max - settings.follow_threshold;
        if self.log.len() == settings.log_cap {
            self.log.pop_front();
        }
        self.log.push_back(line);
        if following {
            self.scroll.scroll_to_bottom();
        }
        cx.notify();
    }

    /// Sends `command` and says whether the engine took it. The panel shows it when it did not.
    fn send(&mut self, command: Command, cx: &mut Context<Self>) -> bool {
        self.engine_gone = self.commands.send(command).is_err();
        cx.notify();
        !self.engine_gone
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
        } else if self.send(Command::AddPeer(id), cx) {
            self.peer_input
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.peer_error = None;
        }
        cx.notify();
    }

    fn copy_host_id(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.snapshot.host_id.clone()));
        self.copied = true;
        let feedback = self.settings.debug_panel.copy_feedback;
        self.copied_reset = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(feedback).await;
            gone::update(&this, cx, |this, cx| {
                this.copied = false;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn host_section(&self, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let ui = self.settings;
        let t = &ui.theme;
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
        let standing_in = s.standing_in.as_ref();
        let standing_in = standing_in.map_or("none", |other| other.agent.display_name());
        section(
            ui,
            "Host",
            vec![
                kv(ui, "name", s.name.clone()),
                kv_mono(ui, "host id", s.host_id.clone()),
                kv_mono(ui, "data dir", s.data_dir.display().to_string()),
                kv(ui, "app version", s.app_version.clone()),
                kv(ui, "selected", s.selected_runtime.display_name()),
                kv(ui, "standing in", standing_in),
                kv(ui, "active turn", active),
            ],
        )
        .child(
            h_flex().pt(t.spacing.xs).child(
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

    fn host_rank_section(&self, now: i64) -> gpui::Div {
        let ui = self.settings;
        let Some(sample) = self.snapshot.host_rank else {
            return section(ui, "Host rank", vec![kv(ui, "status", "Measuring…")]);
        };
        let rank = sample.rank;
        let cpu = rank.compute;
        let standing = match self.snapshot.schedule_rank {
            ScheduleRank::WaitingForPeers => "Waiting for peers".to_string(),
            ScheduleRank::NotEligible => "Not eligible".to_string(),
            ScheduleRank::Ranked { position, eligible } => {
                format!("#{position} of {eligible} eligible hosts")
            }
        };
        let power = if !sample.power_known {
            "Unknown"
        } else if rank.plugged_in {
            "AC power"
        } else {
            "Battery"
        };
        let memory = sample.available_memory_bytes.map_or_else(
            || "Unknown".to_string(),
            |bytes| {
                if bytes >= 1 << 30 {
                    format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64)
                } else {
                    format!("{} MiB", bytes >> 20)
                }
            },
        );
        let network = match rank.connectivity {
            Connectivity::Ethernet => "Ethernet",
            Connectivity::Wifi => "Wi-Fi",
            Connectivity::Metered => match sample.network_interface {
                Some(NetworkInterface::Wifi) => "Wi-Fi · metered",
                Some(NetworkInterface::Ethernet) => "Ethernet · metered",
                Some(NetworkInterface::Cellular) => "Cellular · metered",
                None => "Metered",
            },
            Connectivity::Unknown => "Unknown",
        };
        let cores = if cpu.logical_cores == 0 {
            "Unknown".to_string()
        } else {
            format!("{} of {} available", cpu.available_cores, cpu.logical_cores)
        };
        let load = sample
            .cpu_usage_percent
            .map_or_else(|| "Unknown".to_string(), |n| format!("{n}%"));
        let frequency = if cpu.frequency_mhz == 0 {
            "Unknown".to_string()
        } else {
            format!("{} MHz at startup", thousands(cpu.frequency_mhz))
        };
        section(
            ui,
            "Host rank",
            vec![
                kv_colored(ui, "scheduling", standing, ui.theme.palette.foreground),
                kv(ui, "power", power),
                kv(ui, "available RAM", memory),
                kv(ui, "network", network),
                kv(ui, "logical cores", cores),
                kv(ui, "CPU usage", load),
                kv(ui, "CPU clock", frequency),
                kv(ui, "sampled", timestamp(sample.measured_at_ms, now)),
            ],
        )
    }

    fn runtime_section(&self, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let ui = self.settings;
        let t = &ui.theme;
        let r = &self.snapshot.runtime;
        let (state, color) = match &r.state {
            RuntimeState::Stopped => ("stopped".to_string(), t.palette.subtle_foreground),
            RuntimeState::Preparing { step } => (format!("preparing: {step}"), t.palette.yellow),
            RuntimeState::Starting => ("starting".into(), t.palette.yellow),
            RuntimeState::Ready => ("ready".into(), t.palette.green),
            RuntimeState::Busy => ("busy".into(), t.palette.accent),
            RuntimeState::Draining => ("draining".into(), t.palette.yellow),
            RuntimeState::Failed { error } => (format!("failed: {error}"), t.palette.red),
        };
        let mut rows = vec![
            kv(ui, "kind", r.kind.display_name()),
            kv_colored(ui, "state", state, color),
        ];
        match &r.description {
            Some(d) => {
                rows.push(kv_mono(ui, "install", or_dash(&d.install)));
                rows.push(kv_mono(ui, "command", or_dash(&d.command)));
                rows.push(kv_mono(ui, "session cwd", or_dash(&d.session_cwd)));
                rows.push(kv(ui, "versions", version_list(&d.versions)));
            }
            None => rows.push(kv(ui, "install", "—")),
        }
        match &r.agent {
            Some(a) => {
                rows.push(kv(ui, "agent", format!("{} {}", a.name, a.version)));
                rows.push(kv(ui, "protocol", format!("v{}", a.protocol_version)));
                let advertised = feature_names(a.advertised.iter().copied());
                rows.push(kv(ui, "advertised", advertised));
                // Pretty-printed (`{:#}`), so it wraps at line ends instead of mid-token.
                rows.push(kv_mono(ui, "capabilities", format!("{:#}", a.capabilities)));
            }
            None => rows.push(kv(ui, "agent", "—")),
        }
        rows.push(kv_mono(
            ui,
            "session",
            r.session_id.clone().unwrap_or_else(|| "—".into()),
        ));
        let context = match (r.context_used, r.context_size) {
            (Some(used), Some(size)) => format!("{} / {}", thousands(used), thousands(size)),
            (Some(used), None) => thousands(used),
            (None, Some(size)) => format!("— / {}", thousands(size)),
            (None, None) => "—".into(),
        };
        rows.push(kv(ui, "context", context));
        rows.push(kv(
            ui,
            "last turn",
            r.last_turn_ms.map_or_else(|| "—".into(), duration_ms),
        ));
        rows.push(kv(ui, "restarts", r.restart_count.to_string()));
        rows.push(kv(
            ui,
            "started",
            r.started_at_ms
                .map_or_else(|| "—".into(), |t| timestamp(t, now)),
        ));
        section(ui, "Runtime", rows)
            .child(
                h_flex().pt(t.spacing.xs).child(
                    Button::new("restart-runtime")
                        .small()
                        .label("Restart runtime")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.send(Command::RestartRuntime, cx);
                        })),
                ),
            )
            .into_any_element()
    }

    /// What the version found of each runtime has.
    fn features_section(&self) -> gpui::Div {
        let ui = self.settings;
        let rows = RuntimeKind::ALL.map(|kind| {
            let features = self.snapshot.features.get(&kind).into_iter();
            let names = feature_names(features.flat_map(Features::iter));
            kv(ui, kind.to_string(), names)
        });
        section(ui, "Features", rows.into())
    }

    fn model_section(&self) -> AnyElement {
        let ui = self.settings;
        let t = &ui.theme;
        let m = &self.snapshot.model;
        let (state, color) = match &m.state {
            ModelState::Checking => ("checking".to_string(), t.palette.yellow),
            ModelState::Installing { step } => (format!("installing: {step}"), t.palette.yellow),
            ModelState::Updating { step } => (format!("updating: {step}"), t.palette.yellow),
            ModelState::Starting => ("starting".into(), t.palette.yellow),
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
                (format!("pulling: {status}{progress}"), t.palette.yellow)
            }
            ModelState::Ready => ("ready".into(), t.palette.green),
            ModelState::Failed(e) => (format!("failed: {}", e.text()), t.palette.red),
        };
        section(
            ui,
            "Model",
            vec![
                kv_mono(ui, "endpoint", m.endpoint.clone()),
                kv_colored(ui, "state", state, color),
                kv(
                    ui,
                    "managed",
                    if m.managed {
                        "yes (started by EVY)"
                    } else {
                        "no"
                    },
                ),
                kv(
                    ui,
                    "version",
                    m.version.clone().unwrap_or_else(|| "—".into()),
                ),
                kv_mono(ui, "model", m.model.clone()),
                kv(ui, "loaded", if m.loaded { "yes" } else { "no" }),
                kv(ui, "runner", m.runner.clone().unwrap_or_else(|| "—".into())),
                kv(
                    ui,
                    "context",
                    m.context_length.map_or_else(|| "—".into(), thousands),
                ),
            ],
        )
        .into_any_element()
    }

    fn peers_section(&self, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let ui = self.settings;
        let t = &ui.theme;
        let peers = self.snapshot.peers.iter().map(|p| {
            let (state, color) = match p.state {
                PeerState::Connected => ("connected", t.palette.green),
                PeerState::Connecting => ("connecting", t.palette.yellow),
                PeerState::Disconnected => ("disconnected", t.palette.subtle_foreground),
            };
            let path = p.path.as_ref().map_or_else(
                || "—".into(),
                |path| {
                    let kind = match path.kind {
                        PeerPathKind::Direct => "direct",
                        PeerPathKind::Relay => "relay",
                    };
                    format!("{kind} {}", path.addr)
                },
            );
            let id = p.id.clone();
            v_flex()
                .gap(t.spacing.xxs)
                .p(t.spacing.md)
                .rounded(t.radii.medium)
                .border(t.border_width)
                .border_color(t.palette.border)
                .child(
                    h_flex()
                        .gap(t.spacing.md)
                        .child(
                            div()
                                .flex_none()
                                .size(t.status_dot)
                                .rounded_full()
                                .bg(color),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(t.palette.foreground)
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
                                    this.send(Command::RemovePeer(id.clone()), cx);
                                })),
                        ),
                )
                .child(kv_mono(ui, "id", p.id.clone()))
                .child(kv_colored(ui, "state", state, color))
                .child(kv_mono(ui, "path", path))
                .child(kv(
                    ui,
                    "last sync",
                    p.last_sync_ms
                        .map_or_else(|| "—".into(), |t| timestamp(t, now)),
                ))
                .child(kv(
                    ui,
                    "records",
                    format!(
                        "{} sent · {} received",
                        thousands(p.records_sent),
                        thousands(p.records_received)
                    ),
                ))
                .when_some(p.last_error.clone(), |el, e| {
                    el.child(kv_colored(ui, "last error", e, t.palette.red))
                })
                .into_any_element()
        });
        let add =
            v_flex()
                .gap(t.spacing.xs)
                .pt(t.spacing.xs)
                .child(
                    h_flex()
                        .gap(t.spacing.md)
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.peer_input)
                                    .id("add-peer-input")
                                    .small()
                                    .font_family(t.mono_font.as_str()),
                            ),
                        )
                        .child(Button::new("add-peer").small().label("Add peer").on_click(
                            cx.listener(|this, _, window, cx| this.add_peer(window, cx)),
                        )),
                )
                .when_some(self.peer_error.clone(), |el, e| {
                    el.child(div().text_color(t.palette.red).child(e))
                });
        let mut body = v_flex().gap(t.spacing.md);
        if self.snapshot.peers.is_empty() {
            body = body.child(
                div()
                    .text_color(t.palette.subtle_foreground)
                    .child("No peers. Add another host's ID to sync with it."),
            );
        }
        section_with(ui, "Peers", body.children(peers).child(add)).into_any_element()
    }

    fn store_section(&self) -> AnyElement {
        let ui = self.settings;
        let s = &self.snapshot;
        let mut rows = vec![
            kv(ui, "conversations", thousands(s.counts.conversations)),
            kv(ui, "turns", thousands(s.counts.turns)),
            kv(ui, "records", thousands(s.counts.records)),
            kv(ui, "runtime sessions", thousands(s.counts.runtime_sessions)),
        ];
        if s.cursors.is_empty() {
            rows.push(kv(ui, "cursors", "—"));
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
                ui,
                format!("cursor {}", short_id(origin)),
                format!("{} ({who})", thousands(*seq)),
            ));
        }
        section(ui, "Store", rows).into_any_element()
    }

    /// Counts only: no question, effect, details or grant subject.
    fn parts_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let ui = self.settings;
        let parts = &self.snapshot.parts;
        let mut body = v_flex().gap(ui.theme.spacing.md);
        if parts.is_empty() {
            body = body.child(kv(ui, "parts", "none"));
        }
        let parts = parts.iter().map(|part| self.part_rows(part, cx));
        section_with(ui, "Parts", body.children(parts)).into_any_element()
    }

    /// How a part is, what its last full check was asked for, and what it can do without.
    fn part_rows(&self, part: &PartStatus, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let ui = self.settings;
        let palette = &ui.theme.palette;
        let (id, name) = (part.id, part.id.as_str());
        let (health, color) = match &part.health {
            PartHealth::Ready => ("ready".to_owned(), palette.green),
            PartHealth::Failed { reason } => (format!("failed: {reason}"), palette.red),
            PartHealth::Checking => {
                let waits_for = part
                    .waits_for
                    .map(|other| format!("waits for {}", other.as_str()));
                let why = waits_for.or_else(|| part.step.clone());
                let why = why.map_or_else(String::new, |why| format!(": {why}"));
                (format!("checking{why}"), palette.yellow)
            }
        };
        let sub_checks = part.sub_checks.iter().map(|sub| match &sub.failure {
            None => kv(ui, sub.name.clone(), "works"),
            Some(why) => kv_colored(ui, sub.name.clone(), why.clone(), palette.yellow),
        });
        let again = Button::new(SharedString::from(format!("check-{name}")))
            .ghost()
            .xsmall()
            .label("Check again")
            .on_click(cx.listener(move |this, _, _, cx| {
                this.send(Command::CheckPart(id), cx);
            }));
        v_flex()
            .id(SharedString::from(format!("debug-part-{name}")))
            .test_support()
            .aria_label(format!("{name} {health}"))
            .gap(ui.theme.spacing.xs)
            .child(
                h_flex()
                    .items_start()
                    .child(kv_colored(ui, name, health, color).flex_1().min_w_0())
                    .child(again),
            )
            .children(part.checked.clone().map(|what| kv(ui, "checked", what)))
            .children(sub_checks)
    }

    fn permissions_section(&self) -> AnyElement {
        let ui = self.settings;
        let s = &self.snapshot;
        let pending = u64::try_from(s.pending_approvals.len()).unwrap_or(u64::MAX);
        let grants = u64::try_from(s.grants.len()).unwrap_or(u64::MAX);
        section(
            ui,
            "Permissions",
            vec![
                kv(ui, "pending questions", thousands(pending)),
                kv(ui, "remembered grants", thousands(grants)),
            ],
        )
        .into_any_element()
    }

    fn switch_section(&self, now: i64) -> AnyElement {
        let ui = self.settings;
        let t = &ui.theme;
        let rows = match &self.snapshot.switch {
            None => vec![kv(ui, "switch", "none")],
            Some(sw) => {
                let step = match sw.step {
                    SwitchStep::Prepare => "prepare",
                    SwitchStep::Drain => "drain",
                    SwitchStep::Start => "start",
                    SwitchStep::Commit => "commit",
                    SwitchStep::RollBack => "roll back",
                };
                let mut rows = vec![
                    kv(ui, "from → to", format!("{} → {}", sw.from, sw.to)),
                    kv(ui, "step", step),
                    kv(ui, "started", timestamp(sw.started_at_ms, now)),
                ];
                rows.push(match &sw.error {
                    Some(e) => kv_colored(ui, "error", e.clone(), t.palette.red),
                    None => kv(ui, "error", "—"),
                });
                rows
            }
        };
        section(ui, "Switch", rows).into_any_element()
    }

    fn log_section(&self) -> impl IntoElement {
        let ui = self.settings;
        let t = &ui.theme;
        let title = h_flex()
            .justify_between()
            .child(section_title(ui, "Log"))
            .child(
                div()
                    .text_color(t.palette.subtle_foreground)
                    .child(format!("{} lines", self.log.len())),
            );
        let lines = v_flex()
            .font_family(t.mono_font.as_str())
            .text_size(t.text.small)
            .line_height(t.line_heights.small)
            .text_color(t.palette.secondary_foreground)
            .when(self.log.is_empty(), |el| {
                el.child(
                    div()
                        .text_color(t.palette.subtle_foreground)
                        .child("No log lines yet."),
                )
            })
            .children(self.log.iter().map(|l| {
                let level = match l.level {
                    LogLevel::Debug => t.palette.subtle_foreground,
                    LogLevel::Info => t.palette.muted_foreground,
                    LogLevel::Warn => t.palette.yellow,
                    LogLevel::Error => t.palette.red,
                };
                h_flex()
                    .items_start()
                    .gap(t.spacing.md)
                    .child(
                        div()
                            .flex_none()
                            .text_color(t.palette.subtle_foreground)
                            .child(clock(l.ts_ms)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(ui.debug_panel.log_level_width)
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
            .px(t.spacing.xl)
            .py(t.spacing.lg)
            .gap(t.spacing.md)
            .child(title)
            .child(lines)
    }
}

impl Render for DebugPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_ms();
        let ui = self.settings;
        let t = &ui.theme;
        v_flex()
            .id("debug-panel")
            .test_support()
            .size_full()
            .bg(t.palette.panel)
            .text_size(t.text.small)
            .child(panel::titlebar(
                "debug-titlebar",
                "Debug",
                AppAction::ToggleDebugPanel,
                window,
                cx,
            ))
            .when(self.engine_gone, |el| {
                el.child(panel::engine_gone("debug-engine-gone", ui))
            })
            .child(
                v_flex()
                    .id("debug-sections")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(self.host_section(now, cx))
                    .child(self.host_rank_section(now))
                    .child(self.runtime_section(now, cx))
                    .child(self.model_section())
                    .child(self.peers_section(now, cx))
                    .child(self.features_section())
                    .child(self.parts_section(cx))
                    .child(self.store_section())
                    .child(self.permissions_section())
                    .child(self.switch_section(now))
                    .child(self.log_section()),
            )
    }
}

fn or_dash(s: &str) -> String {
    if s.is_empty() {
        "—".into()
    } else {
        s.to_string()
    }
}

fn feature_names(features: impl Iterator<Item = Feature>) -> String {
    let names: Vec<&str> = features.map(Feature::as_str).collect();
    or_dash(&names.join(", "))
}

/// `pi 1.8.0, pi-acp 47dacdf9`.
fn version_list(versions: &BTreeMap<String, String>) -> String {
    let versions: Vec<String> = (versions.iter())
        .map(|(part, version)| format!("{part} {version}"))
        .collect();
    or_dash(&versions.join(", "))
}

fn section_title(ui: &DesktopSettings, title: &'static str) -> impl IntoElement {
    let t = &ui.theme;
    div()
        .text_size(t.text.small)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.palette.muted_foreground)
        .child(title.to_uppercase())
}

fn section_with(ui: &DesktopSettings, title: &'static str, body: impl IntoElement) -> gpui::Div {
    let t = &ui.theme;
    v_flex()
        .px(t.spacing.xl)
        .py(t.spacing.lg)
        .gap(t.spacing.md)
        .border_b(t.border_width)
        .border_color(t.palette.border)
        .child(section_title(ui, title))
        .child(body)
}

fn section(ui: &DesktopSettings, title: &'static str, rows: Vec<gpui::Div>) -> gpui::Div {
    section_with(ui, title, v_flex().gap(ui.theme.spacing.xs).children(rows))
}

fn kv_base(ui: &DesktopSettings, key: impl Into<SharedString>, value: gpui::Div) -> gpui::Div {
    let t = &ui.theme;
    h_flex()
        .items_start()
        .line_height(t.line_heights.small)
        .gap(t.spacing.lg)
        .child(
            div()
                .flex_none()
                .w(ui.debug_panel.field_key_width)
                .text_color(t.palette.subtle_foreground)
                .child(key.into()),
        )
        .child(value.flex_1().min_w_0())
}

fn kv(
    ui: &DesktopSettings,
    key: impl Into<SharedString>,
    value: impl Into<SharedString>,
) -> gpui::Div {
    kv_base(
        ui,
        key,
        div()
            .text_color(ui.theme.palette.secondary_foreground)
            .child(value.into()),
    )
}

fn kv_colored(
    ui: &DesktopSettings,
    key: impl Into<SharedString>,
    value: impl Into<SharedString>,
    color: Hsla,
) -> gpui::Div {
    kv_base(ui, key, div().text_color(color).child(value.into()))
}

fn kv_mono(
    ui: &DesktopSettings,
    key: impl Into<SharedString>,
    value: impl Into<SharedString>,
) -> gpui::Div {
    let t = &ui.theme;
    kv_base(
        ui,
        key,
        div()
            .font_family(t.mono_font.clone())
            .text_size(t.text.small)
            .text_color(t.palette.secondary_foreground)
            .child(value.into()),
    )
}
