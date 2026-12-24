//! The permissions panel: the permissions EVY remembers on this host, each with Revoke, and the
//! permission history. Neither is ever added to the transcript.

use std::collections::{HashMap, HashSet};

use evy_host::api::{ApprovalKind, AuditOutcome, AuditView, Command, GrantView, RevokeOutcome};
use evy_host::record::now_ms;
use gpui::{
    AnyElement, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _,
    Task, div, prelude::FluentBuilder as _, relative,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    scroll::ScrollableElement as _,
    v_flex,
};

use super::{ChatView, EngineLink};
use crate::format::{escape_controls, relative_time, short_date};
use crate::settings::ThemeSettings;

#[derive(Debug, Default)]
pub(super) struct Permissions {
    panel_open: bool,
    panel_scroll: ScrollHandle,
    /// Grants whose withdrawal has not been answered yet. A second click sends nothing.
    /// Cleared when `Event::GrantRevoked` arrives, and dropped if a snapshot no longer lists them.
    revoking: HashSet<String>,
    /// A failed withdrawal can be retried on the same row.
    revoke_error: HashMap<String, String>,
    /// A successful withdrawal can remove the row before its refresh warning arrives.
    refresh_error: Option<String>,
    /// A panel command did not reach EVY.
    panel_failure: bool,
    /// The last permission history a current read returned, newest first. Absent until a read
    /// succeeds. A failed read is [`Self::history_error`], not an empty list.
    history: Option<Vec<AuditView>>,
    /// The read in flight failed. Not "nothing has happened".
    history_error: Option<String>,
    /// Bumped for each read and when the panel closes, so an older reply is dropped.
    history_generation: u64,
    /// Drop the receiver when the panel closes or a newer read replaces it.
    history_read: Option<Task<()>>,
}

fn outcome_label(outcome: AuditOutcome) -> &'static str {
    match outcome {
        AuditOutcome::Requested => "Asked",
        AuditOutcome::Allowed => "Allowed",
        AuditOutcome::Denied => "Declined",
        AuditOutcome::Revoked => "Withdrawn",
        AuditOutcome::Dispatched => "Started",
        AuditOutcome::Completed => "Done",
        AuditOutcome::Failed => "Failed",
        AuditOutcome::Unknown => "Not sure it happened",
    }
}

fn outcome_color(t: &ThemeSettings, outcome: AuditOutcome) -> Hsla {
    match outcome {
        AuditOutcome::Allowed | AuditOutcome::Completed => t.palette.green,
        AuditOutcome::Failed => t.palette.red,
        AuditOutcome::Unknown | AuditOutcome::Dispatched => t.palette.yellow,
        AuditOutcome::Requested | AuditOutcome::Denied | AuditOutcome::Revoked => {
            t.palette.muted_foreground
        }
    }
}

fn grant_text(grant: &GrantView) -> String {
    let category = escape_controls(&grant.category);
    let mut parts = vec![match grant.kind {
        ApprovalKind::Access => format!("EVY can see {category}"),
        ApprovalKind::Action => format!("EVY can take {category} actions"),
    }];
    parts.extend(grant.account.as_deref().map(escape_controls));
    parts.extend(grant.scope.as_deref().map(escape_controls));
    parts.join(" · ")
}

impl ChatView {
    pub fn permissions_open(&self) -> bool {
        self.permissions.panel_open
    }

    pub fn permission_history(&self) -> Option<&[AuditView]> {
        self.permissions.history.as_deref()
    }

    /// After a snapshot or the engine stopping: forget withdrawals of grants that are gone, and
    /// close the panel once nothing answers it.
    pub(super) fn sync_permissions(&mut self) {
        let grants: HashSet<&str> = self.snapshot.grants.iter().map(|g| g.id.as_str()).collect();
        let p = &mut self.permissions;
        p.revoking.retain(|id| grants.contains(id.as_str()));
        p.revoke_error.retain(|id, _| grants.contains(id.as_str()));
        if self.engine != EngineLink::Open {
            p.panel_open = false;
            p.history = None;
            p.history_error = None;
            p.history_generation = p.history_generation.wrapping_add(1);
        }
    }

    pub(super) fn toggle_permissions(&mut self, cx: &mut Context<Self>) {
        self.permissions.panel_open = !self.permissions.panel_open;
        self.permissions.panel_failure = false;
        if !self.permissions.panel_open {
            self.permissions.history_generation =
                self.permissions.history_generation.wrapping_add(1);
            self.permissions.history_error = None;
            self.permissions.history_read = None;
        }
        cx.notify();
    }

    fn revoke(&mut self, grant: &str, cx: &mut Context<Self>) {
        if self.permissions.revoking.contains(grant)
            || !self.snapshot.grants.iter().any(|g| g.id == grant)
        {
            return;
        }
        let sent = self.commands.send(Command::RevokeGrant {
            grant: grant.to_string(),
        });
        match sent {
            Ok(()) => {
                self.permissions.revoke_error.remove(grant);
                self.permissions.revoking.insert(grant.to_string());
            }
            Err(_) => self.permissions.panel_failure = true,
        }
        cx.notify();
    }

    /// `Event::GrantRevoked`: the withdrawal is no longer in flight. The grant stays listed
    /// until a snapshot drops it. A failed write can be retried; a failed refresh means it
    /// committed.
    pub(super) fn grant_revoked(
        &mut self,
        grant: &str,
        outcome: &RevokeOutcome,
        cx: &mut Context<Self>,
    ) {
        self.permissions.revoking.remove(grant);
        match outcome {
            RevokeOutcome::RefreshFailed { message } => {
                self.permissions.refresh_error = Some(message.clone());
            }
            RevokeOutcome::Failed { message } => {
                self.permissions
                    .revoke_error
                    .insert(grant.to_string(), message.clone());
            }
            RevokeOutcome::Revoked | RevokeOutcome::Absent => {
                self.permissions.refresh_error = None;
                self.permissions.revoke_error.remove(grant);
            }
        }
        cx.notify();
    }

    fn request_history(&mut self, cx: &mut Context<Self>) {
        if self.engine != EngineLink::Open {
            self.permissions.panel_failure = true;
            cx.notify();
            return;
        }
        self.permissions.history_generation = self.permissions.history_generation.wrapping_add(1);
        let generation = self.permissions.history_generation;
        self.permissions.history_error = None;
        let history = self.history.clone();
        self.permissions.history_read = Some(cx.spawn(async move |this, cx| {
            let reply = crate::history::permissions(&history).await;
            crate::gone::update(&this, cx, |this, cx| {
                this.apply_permission_history(generation, reply, cx);
            });
        }));
        cx.notify();
    }

    fn apply_permission_history(
        &mut self,
        generation: u64,
        reply: Result<Vec<AuditView>, String>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.permissions.history_generation || !self.permissions.panel_open {
            return;
        }
        match reply {
            Ok(rows) => {
                self.permissions.history = Some(rows);
                self.permissions.history_error = None;
            }
            Err(message) => self.permissions.history_error = Some(message),
        }
        cx.notify();
    }

    pub(super) fn render_permissions(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.permissions.panel_open {
            return None;
        }
        let settings = self.settings;
        let t = &settings.theme;
        let grants = &self.snapshot.grants;

        Some(
            v_flex()
                .id("permissions")
                .test_support()
                .block_mouse_except_scroll()
                .flex_none()
                .max_h(relative(settings.chat.approval.panel_max_height_fraction))
                .overflow_y_scroll()
                .track_scroll(&self.permissions.panel_scroll)
                .mx(t.spacing.xxxl)
                .my(t.spacing.md)
                .p(t.spacing.lg)
                .gap(t.spacing.lg)
                .rounded(t.radii.medium)
                .bg(t.palette.panel)
                .border(t.border_width)
                .border_color(t.palette.border_strong)
                .text_size(t.text.normal)
                .child(
                    h_flex()
                        .justify_between()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.palette.foreground)
                                .child("Permissions"),
                        )
                        .child(
                            Button::new("close-permissions")
                                .ghost()
                                .small()
                                .label("Close")
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.toggle_permissions(cx)),
                                ),
                        ),
                )
                .child(section_heading(t, "What EVY may do without asking"))
                .when(grants.is_empty(), |el| {
                    el.child(
                        div()
                            .text_color(t.palette.muted_foreground)
                            .child("EVY isn't remembering any permissions."),
                    )
                })
                .when_some(self.permissions.refresh_error.clone(), |el, message| {
                    el.child(
                        div()
                            .id("grants-refresh-error")
                            .test_support()
                            .aria_label(message.clone())
                            .text_size(t.text.small)
                            .text_color(t.palette.red)
                            .child(message),
                    )
                })
                .children(
                    grants
                        .iter()
                        .enumerate()
                        .map(|(i, grant)| self.render_grant(i, grant, cx)),
                )
                .child(
                    h_flex()
                        .justify_between()
                        .child(section_heading(t, "What EVY did"))
                        .child(
                            Button::new("show-history")
                                .small()
                                .label("What did EVY do?")
                                .on_click(cx.listener(|this, _, _, cx| this.request_history(cx))),
                        ),
                )
                .children(self.render_history())
                .when(self.permissions.panel_failure, |el| {
                    el.child(
                        div()
                            .text_size(t.text.small)
                            .text_color(t.palette.red)
                            .child("EVY isn't running, so nothing changed."),
                    )
                })
                .vertical_scrollbar(&self.permissions.panel_scroll)
                .into_any_element(),
        )
    }

    fn render_grant(
        &self,
        i: usize,
        grant: &GrantView,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let t = &self.settings.theme;
        let text = grant_text(grant);
        let revoking = self.permissions.revoking.contains(&grant.id);
        let error = self.permissions.revoke_error.get(&grant.id).cloned();
        let id = grant.id.clone();
        let error_id = id.clone();
        h_flex()
            .id(SharedString::from(format!("grant-{i}")))
            .test_support()
            .aria_label(text.clone())
            .gap(t.spacing.lg)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_color(t.palette.foreground).child(text))
                    .child(
                        div()
                            .text_size(t.text.small)
                            .text_color(t.palette.muted_foreground)
                            .child(format!("Expires {}", short_date(grant.expires_at_ms))),
                    )
                    .when_some(error, |el, message| {
                        el.child(
                            div()
                                .id(SharedString::from(format!("revoke-error-{error_id}")))
                                .test_support()
                                .aria_label(message.clone())
                                .text_size(t.text.small)
                                .text_color(t.palette.red)
                                .child(message),
                        )
                    }),
            )
            .child(
                Button::new(SharedString::from(format!("revoke-{}", grant.id)))
                    .small()
                    .label(if revoking { "Revoking…" } else { "Revoke" })
                    .disabled(revoking)
                    .on_click(cx.listener(move |this, _, _, cx| this.revoke(&id, cx))),
            )
    }

    /// The last history read: its error, or its lines. `None` until I ask for it.
    fn render_history(&self) -> Option<AnyElement> {
        let t = &self.settings.theme;
        let now = now_ms();
        if let Some(message) = self.permissions.history_error.clone() {
            Some(
                div()
                    .id("permission-history-error")
                    .test_support()
                    .aria_label(message.clone())
                    .text_size(t.text.small)
                    .text_color(t.palette.red)
                    .child(message)
                    .into_any_element(),
            )
        } else {
            self.permissions.history.as_ref().map(|history| {
                v_flex()
                    .gap(t.spacing.sm)
                    .when(history.is_empty(), |el| {
                        el.child(
                            div()
                                .id("permission-history-empty")
                                .test_support()
                                .aria_label("EVY hasn't asked for anything yet.")
                                .text_color(t.palette.muted_foreground)
                                .child("EVY hasn't asked for anything yet."),
                        )
                    })
                    .children(
                        history
                            .iter()
                            .enumerate()
                            .map(|(i, line)| history_row(t, i, line, now)),
                    )
                    .into_any_element()
            })
        }
    }
}

fn history_row(
    t: &ThemeSettings,
    i: usize,
    line: &AuditView,
    now: i64,
) -> impl IntoElement + use<> {
    let label = outcome_label(line.outcome);
    let summary = escape_controls(&line.summary);
    h_flex()
        .id(SharedString::from(format!("history-{i}")))
        .test_support()
        .aria_label(format!("{label}: {summary}"))
        .items_start()
        .gap(t.spacing.md)
        .child(
            div()
                .flex_none()
                .px(t.spacing.sm)
                .rounded(t.radii.small)
                .bg(t.palette.elevated)
                .text_size(t.text.small)
                .text_color(outcome_color(t, line.outcome))
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(t.palette.secondary_foreground)
                .child(summary),
        )
        // The decision table alone would not have asked: EVY's own check did.
        .when(line.added_by_evy, |el| {
            let added = "EVY added this check";
            el.child(
                div()
                    .id(SharedString::from(format!("history-{i}-added")))
                    .test_support()
                    .aria_label(added)
                    .flex_none()
                    .px(t.spacing.sm)
                    .rounded(t.radii.small)
                    .bg(t.palette.elevated)
                    .text_size(t.text.small)
                    .text_color(t.palette.muted_foreground)
                    .child(added),
            )
        })
        .child(
            div()
                .flex_none()
                .text_size(t.text.small)
                .text_color(t.palette.subtle_foreground)
                .child(relative_time(line.ts_ms, now)),
        )
}

fn section_heading(t: &ThemeSettings, text: &'static str) -> impl IntoElement + use<> {
    div()
        .text_size(t.text.small)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.palette.muted_foreground)
        .child(text)
}
