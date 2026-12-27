//! The Tools panel: every tool EVY uses, its version and what EVY does with it now, and the buttons
//! to install, update or remove one, below the sections of the model, of what answers and of my
//! Google account. The host decides which of those it offers; the panel draws them.

use evy_contracts::fill;
use evy_contracts::installs::{Source, ToolAction, ToolActivity, ToolView, UpdateState};
use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::{Command, Commands, HostSnapshot};
use evy_host::fresh::now_ms;
use gpui::{
    AnyElement, AppContext as _, ClickEvent, Context, Entity, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Point, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled, Window, prelude::FluentBuilder as _,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};

use crate::accounts_section::AccountsSection;
use crate::answers_section::AnswersSection;
use crate::format::{ago, capitalized};
use crate::model_section::ModelSection;
use crate::panel::{self, line};
use crate::settings::{AppAction, DesktopSettings, current};

#[derive(Debug)]
pub struct ToolsPanel {
    settings: &'static DesktopSettings,
    commands: Commands,
    tools: Vec<ToolView>,
    model: Entity<ModelSection>,
    answers: Entity<AnswersSection>,
    accounts: Entity<AccountsSection>,
    /// The tool whose removal I have to confirm.
    removing: Option<String>,
    scroll: ScrollHandle,
    /// The last command found no engine.
    engine_gone: bool,
}

impl ToolsPanel {
    pub fn new(commands: Commands, snapshot: &HostSnapshot, cx: &mut Context<Self>) -> Self {
        ToolsPanel {
            model: cx.new(|cx| ModelSection::new(commands.clone(), snapshot, cx)),
            answers: cx.new(|cx| AnswersSection::new(commands.clone(), snapshot, cx)),
            accounts: cx.new(|cx| AccountsSection::new(commands.clone(), snapshot, cx)),
            settings: current(cx),
            commands,
            tools: snapshot.tools.clone(),
            removing: None,
            scroll: ScrollHandle::new(),
            engine_gone: false,
        }
    }

    pub fn set_snapshot(&mut self, snapshot: &HostSnapshot, cx: &mut Context<Self>) {
        self.model
            .update(cx, |model, cx| model.set_snapshot(snapshot, cx));
        self.answers
            .update(cx, |answers, cx| answers.set_snapshot(snapshot, cx));
        self.accounts
            .update(cx, |accounts, cx| accounts.set_snapshot(snapshot, cx));
        self.set_tools(&snapshot.tools, cx);
    }

    fn set_tools(&mut self, tools: &[ToolView], cx: &mut Context<Self>) {
        if self.tools == tools {
            return;
        }
        self.tools = tools.to_vec();
        let removable = |name: &String| {
            let tool = self.tools.iter().find(|tool| tool.tool == *name);
            tool.is_some_and(|tool| tool.actions.contains(&ToolAction::Remove))
        };
        self.removing = self.removing.take().filter(removable);
        cx.notify();
    }

    fn cancel_removal(&mut self, cx: &mut Context<Self>) {
        self.removing = None;
        cx.notify();
    }

    /// Takes back what waits for me to confirm it.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| model.cancel(cx));
        self.accounts.update(cx, AccountsSection::cancel);
        self.cancel_removal(cx);
    }

    /// Opens the form that chooses another address and model, in sight.
    pub fn choose_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.scroll.set_offset(Point::default());
        self.model.update(cx, |model, cx| model.choose(window, cx));
    }

    fn send(&mut self, command: Command, cx: &mut Context<Self>) {
        self.engine_gone = self.commands.send(command).is_err();
        cx.notify();
    }

    /// Asks the engine for `action`, except a removal, which I confirm first.
    fn act(&mut self, action: ToolAction, tool: String, cx: &mut Context<Self>) {
        if action == ToolAction::Remove {
            self.removing = Some(tool);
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
        if let Some(tool) = self.removing.take() {
            let action = ToolAction::Remove;
            self.send(Command::ChangeTool { tool, action }, cx);
        }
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
        v_flex()
            .id(SharedString::from(format!("tool-{}", tool.tool)))
            .test_support()
            .px(t.spacing.xl)
            .py(t.spacing.lg)
            .gap(t.spacing.xs)
            .line_height(t.line_heights.small)
            .border_b(t.border_width)
            .border_color(t.palette.border)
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
            UpdateState::Available => {
                let text = match tool.waits_for.map(RuntimeKind::display_name) {
                    Some(agent) => fill(&updates.waits, &[("latest", latest), ("agent", agent)]),
                    None => fill(&updates.available, &[("latest", latest)]),
                };
                (text, palette.accent_hover)
            }
            UpdateState::NotByEvy { reason } => (
                fill(
                    &updates.not_by_evy,
                    &[("latest", latest), ("reason", reason)],
                ),
                palette.yellow,
            ),
            UpdateState::Mine => (updates.mine.clone(), palette.subtle_foreground),
            UpdateState::Unknown => (updates.unknown.clone(), palette.subtle_foreground),
        })
    }

    fn render_buttons(&self, tool: &ToolView, cx: &Context<Self>) -> Option<AnyElement> {
        let t = &self.settings.theme;
        let texts = &self.settings.tools_panel.actions;
        let id = |action: &str| SharedString::from(format!("{action}-tool-{}", tool.tool));
        let row = h_flex().pt(t.spacing.xs).gap(t.spacing.md);
        if self.removing.as_ref() == Some(&tool.tool) {
            let confirm = Button::new(id("confirm-remove"))
                .small()
                .label(texts.confirm_remove.as_str())
                .on_click(cx.listener(|this, event, _, cx| this.confirm_removal(event, cx)));
            let cancel = Button::new(id("cancel-remove"))
                .small()
                .ghost()
                .label(texts.cancel.as_str())
                .on_click(cx.listener(|this, _, _, cx| this.cancel_removal(cx)));
            return Some(row.child(confirm).child(cancel).into_any_element());
        }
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
                    .track_scroll(&self.scroll)
                    .child(self.model.clone())
                    .child(self.answers.clone())
                    .child(self.accounts.clone())
                    .children(tools),
            )
    }
}
