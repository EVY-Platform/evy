//! The Tools panel: my accounts EVY can use, then every tool it uses, its version and what EVY does
//! with it now, and the buttons to install, update or remove one. The host decides which of those it
//! offers; the panel draws them.

mod accounts;

use evy_contracts::accounts::GoogleAccounts;
use evy_contracts::fill;
use evy_contracts::installs::{Source, ToolAction, ToolActivity, ToolView, UpdateState};
use evy_host::api::{Command, Commands};
use evy_host::fresh::now_ms;
use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};

use crate::format::{ago, capitalized, escape_controls};
use crate::panel;
use crate::settings::{AppAction, DesktopSettings, ThemeSettings, current};

#[derive(Debug)]
pub struct ToolsPanel {
    settings: &'static DesktopSettings,
    commands: Commands,
    tools: Vec<ToolView>,
    google: GoogleAccounts,
    /// The removal I have to confirm.
    removing: Option<Removal>,
    /// The last command found no engine.
    engine_gone: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Removal {
    Tool(String),
    /// The Google account of this address.
    Account(String),
}

impl ToolsPanel {
    pub fn new(
        commands: Commands,
        tools: Vec<ToolView>,
        google: GoogleAccounts,
        cx: &Context<Self>,
    ) -> Self {
        ToolsPanel {
            settings: current(cx),
            commands,
            tools,
            google,
            removing: None,
            engine_gone: false,
        }
    }

    pub fn set(&mut self, tools: &[ToolView], google: &GoogleAccounts, cx: &mut Context<Self>) {
        if self.tools == tools && self.google == *google {
            return;
        }
        self.tools = tools.to_vec();
        self.google = google.clone();
        let removable = |removal: &Removal| match removal {
            Removal::Tool(name) => {
                let tool = self.tools.iter().find(|tool| tool.tool == *name);
                tool.is_some_and(|tool| tool.actions.contains(&ToolAction::Remove))
            }
            Removal::Account(email) => {
                (self.google.accounts.iter()).any(|account| account.email == *email)
            }
        };
        self.removing = self.removing.take().filter(removable);
        cx.notify();
    }

    pub fn cancel_removal(&mut self, cx: &mut Context<Self>) {
        self.removing = None;
        cx.notify();
    }

    fn send(&mut self, command: Command, cx: &mut Context<Self>) {
        self.engine_gone = self.commands.send(command).is_err();
        cx.notify();
    }

    /// Asks the engine for `action`, except a removal, which I confirm first.
    fn act(&mut self, action: ToolAction, tool: String, cx: &mut Context<Self>) {
        if action == ToolAction::Remove {
            self.removing = Some(Removal::Tool(tool));
            cx.notify();
        } else {
            self.removing = None;
            self.send(Command::ChangeTool { tool, action }, cx);
        }
    }

    fn confirm_removal(&mut self, event: &ClickEvent, cx: &mut Context<Self>) {
        // The second click of a double-click on Remove, which this button replaces, confirms nothing.
        if event.click_count() > 1 {
            return;
        }
        let command = match self.removing.take() {
            Some(Removal::Tool(tool)) => Command::ChangeTool {
                tool,
                action: ToolAction::Remove,
            },
            Some(Removal::Account(email)) => Command::DisconnectGoogle { email },
            None => return,
        };
        self.send(command, cx);
    }

    fn render_check(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let t = &self.settings.theme;
        let texts = &self.settings.tools_panel;
        let checked = self
            .tools
            .iter()
            .filter_map(|tool| tool.checked_at_ms)
            .max();
        let checked = checked.map_or_else(
            || texts.not_checked.clone(),
            |at| fill(&texts.last_checked, &[("ago", &ago(at, now_ms()))]),
        );
        let checking = (self.tools.iter()).any(|tool| tool.activity == ToolActivity::Checking);
        h_flex()
            .px(t.spacing.xl)
            .py(t.spacing.lg)
            .gap(t.spacing.md)
            .justify_between()
            .border_b(t.border_width)
            .border_color(t.palette.border)
            .child(line("tools-checked", &checked, t.palette.muted_foreground))
            .child(
                Button::new("check-tools")
                    .small()
                    .label(texts.check.as_str())
                    .disabled(checking)
                    .on_click(cx.listener(|this, _, _, cx| this.send(Command::CheckTools, cx))),
            )
    }

    fn render_tool(&self, tool: &ToolView, cx: &Context<Self>) -> impl IntoElement + use<> {
        let t = &self.settings.theme;
        let texts = &self.settings.tools_panel;
        let part = |part: &str| format!("tool-{}-{part}", tool.tool);
        let version =
            (tool.version.as_deref()).map(|version| fill(&texts.version, &[("version", version)]));
        let id = SharedString::from(format!("tool-{}", tool.tool));
        section(t, v_flex().id(id).test_support())
            .child(
                h_flex()
                    .gap(t.spacing.md)
                    .child(
                        line(
                            part("label"),
                            &capitalized(&tool.label),
                            t.palette.foreground,
                        )
                        .flex_1()
                        .text_size(t.text.normal)
                        .font_weight(FontWeight::MEDIUM),
                    )
                    .children(version.map(|version| {
                        line(part("version"), &version, t.palette.secondary_foreground).flex_none()
                    })),
            )
            .child(line(
                part("purpose"),
                &self.purpose(tool),
                t.palette.muted_foreground,
            ))
            .children(
                self.source(tool)
                    .map(|source| line(part("source"), source, t.palette.muted_foreground)),
            )
            .children(
                self.status(tool)
                    .map(|(status, color)| line(part("status"), &status, color)),
            )
            .children(
                (tool.failure.as_deref())
                    .map(|failure| line(part("failure"), failure, t.palette.red)),
            )
            .children(self.render_buttons(tool, cx))
    }

    /// What the tool is for. `config/desktop.json` has a text for each purpose there is.
    fn purpose(&self, tool: &ToolView) -> String {
        let texts = &self.settings.tools_panel;
        if tool.purposes.is_empty() {
            return texts.needed_by_others.clone();
        }
        let purposes = tool.purposes.iter();
        let purposes: Vec<&str> = purposes.map(|p| texts.purposes[*p].as_str()).collect();
        purposes.join(" · ")
    }

    /// Who installed it. `None` while EVY looks for a tool it has not found.
    fn source(&self, tool: &ToolView) -> Option<&'static str> {
        let sources = &self.settings.tools_panel.sources;
        match tool.source {
            Some(Source::Found) => Some(&sources.found),
            Some(Source::InstalledByEvy) => Some(&sources.installed_by_evy),
            None if tool.activity == ToolActivity::Checking => None,
            None => Some(&sources.none),
        }
    }

    /// What EVY does with it now, else whether there is a newer version of the installed one.
    fn status(&self, tool: &ToolView) -> Option<(String, Hsla)> {
        let palette = &self.settings.theme.palette;
        let activities = &self.settings.tools_panel.activities;
        let of_step = |template: &str, step: &str| fill(template, &[("step", step)]);
        let activity = match &tool.activity {
            ToolActivity::Idle => return self.update_status(tool),
            ToolActivity::Waiting => activities.waiting.clone(),
            ToolActivity::Checking => activities.checking.clone(),
            ToolActivity::Installing { step } => of_step(&activities.installing, step),
            ToolActivity::Updating { step } => of_step(&activities.updating, step),
            ToolActivity::GoingBack { step } => of_step(&activities.going_back, step),
            ToolActivity::Removing => activities.removing.clone(),
        };
        Some((activity, palette.yellow))
    }

    fn update_status(&self, tool: &ToolView) -> Option<(String, Hsla)> {
        tool.program.as_ref()?;
        let palette = &self.settings.theme.palette;
        let updates = &self.settings.tools_panel.updates;
        let latest = tool.latest.as_deref().unwrap_or_default();
        Some(match &tool.update {
            UpdateState::UpToDate => (updates.up_to_date.clone(), palette.green),
            UpdateState::Available => (
                fill(&updates.available, &[("latest", latest)]),
                palette.accent_hover,
            ),
            UpdateState::NotByEvy { reason } => (
                fill(
                    &updates.not_by_evy,
                    &[("latest", latest), ("reason", reason)],
                ),
                palette.yellow,
            ),
            UpdateState::Unknown => (updates.unknown.clone(), palette.subtle_foreground),
        })
    }

    fn render_buttons(&self, tool: &ToolView, cx: &Context<Self>) -> Option<AnyElement> {
        let t = &self.settings.theme;
        let texts = &self.settings.tools_panel.actions;
        let id = |action: &str| SharedString::from(format!("{action}-tool-{}", tool.tool));
        if self.removing == Some(Removal::Tool(tool.tool.clone())) {
            return Some(self.render_confirmation(id, cx));
        }
        let row = h_flex().pt(t.spacing.xs).gap(t.spacing.md);
        let buttons = tool.actions.iter().map(|action| {
            let (action, name) = (*action, tool.tool.clone());
            let button = match action {
                ToolAction::Install => id("install"),
                ToolAction::Update => id("update"),
                ToolAction::Remove => id("remove"),
            };
            Button::new(button)
                .small()
                .label(texts.of(action))
                .on_click(cx.listener(move |this, _, _, cx| this.act(action, name.clone(), cx)))
        });
        (!tool.actions.is_empty()).then(|| row.children(buttons).into_any_element())
    }

    /// The buttons that take the place of Remove once I pressed it. `id` names each.
    fn render_confirmation(
        &self,
        id: impl Fn(&str) -> SharedString,
        cx: &Context<Self>,
    ) -> AnyElement {
        let t = &self.settings.theme;
        let texts = &self.settings.tools_panel.actions;
        let confirm = Button::new(id("confirm-remove"))
            .small()
            .label(texts.confirm_remove.as_str())
            .on_click(cx.listener(|this, event, _, cx| this.confirm_removal(event, cx)));
        let cancel = Button::new(id("cancel-remove"))
            .small()
            .ghost()
            .label(texts.cancel.as_str())
            .on_click(cx.listener(|this, _, _, cx| this.cancel_removal(cx)));
        h_flex()
            .pt(t.spacing.xs)
            .gap(t.spacing.md)
            .child(confirm)
            .child(cancel)
            .into_any_element()
    }
}

/// The space and the line around the accounts, and around each tool.
fn section<E: Styled>(t: &ThemeSettings, around: E) -> E {
    around
        .px(t.spacing.xl)
        .py(t.spacing.lg)
        .gap(t.spacing.xs)
        .line_height(t.line_heights.small)
        .border_b(t.border_width)
        .border_color(t.palette.border)
}

/// A line of text. Steps and failures may hold what an installer printed.
fn line<Id: Into<SharedString>>(
    id: Id,
    text: &str,
    color: Hsla,
) -> impl IntoElement + Styled + use<Id> {
    let text = SharedString::from(escape_controls(text));
    div()
        .id(id.into())
        .test_support()
        .min_w_0()
        .text_color(color)
        .aria_label(text.clone())
        .child(text)
}

impl Render for ToolsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ui = self.settings;
        let t = &ui.theme;
        let tools = self.tools.iter();
        let tools: Vec<_> = tools.map(|tool| self.render_tool(tool, cx)).collect();
        v_flex()
            .id("tools-panel")
            .test_support()
            .size_full()
            .bg(t.palette.panel)
            .text_size(t.text.small)
            .child(panel::titlebar(
                "tools-titlebar",
                &ui.tools_panel.title,
                AppAction::ToggleToolsPanel,
                window,
                cx,
            ))
            .when(self.engine_gone, |el| {
                el.child(panel::engine_gone("tools-engine-gone", ui))
            })
            .child(self.render_check(cx))
            .child(
                v_flex()
                    .id("tools-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(self.render_accounts(cx))
                    .children(tools),
            )
    }
}
