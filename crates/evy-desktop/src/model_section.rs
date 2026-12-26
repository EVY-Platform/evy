//! The model's part of the Tools panel: which model EVY calls, which the agents name instead, and the
//! button that gives them EVY's.

use evy_contracts::fill;
use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use evy_host::api::model::ModelUse;
use evy_host::api::{Command, Commands, HostSnapshot, ModelStatus};
use gpui::{
    Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Styled as _, Window, prelude::FluentBuilder as _,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{Disableable as _, Sizable as _, button::Button, v_flex};

use crate::panel::line;
use crate::settings::{DesktopSettings, current};

#[derive(Debug)]
pub(crate) struct ModelSection {
    settings: &'static DesktopSettings,
    commands: Commands,
    status: ModelStatus,
    agents: ModelUse,
}

impl ModelSection {
    pub(crate) fn new(commands: Commands, snapshot: &HostSnapshot, cx: &Context<Self>) -> Self {
        ModelSection {
            settings: current(cx),
            commands,
            status: snapshot.model.clone(),
            agents: snapshot.model_use.clone(),
        }
    }

    pub(crate) fn set_snapshot(&mut self, snapshot: &HostSnapshot, cx: &mut Context<Self>) {
        if self.status != snapshot.model || self.agents != snapshot.model_use {
            self.status = snapshot.model.clone();
            self.agents = snapshot.model_use.clone();
            cx.notify();
        }
    }

    /// What the agents use, when it is not EVY's model.
    fn others(&self) -> Option<String> {
        let texts = &self.settings.tools_panel.model;
        let others = &self.agents.others;
        let mut names = others.values().map(|named| &named.model);
        let first = names.next()?;
        let mut said = if others.len() == RuntimeKind::ALL.len() && names.all(|name| name == first)
        {
            vec![fill(&texts.both, &[("model", first)])]
        } else {
            let one = |(kind, named): (&RuntimeKind, &ModelBinding)| {
                let names = [("agent", kind.display_name()), ("model", &named.model)];
                fill(&texts.one, &names)
            };
            others.iter().map(one).collect()
        };
        let evys = if self.status.local {
            &texts.own_copy
        } else {
            &texts.own_model
        };
        said.push(fill(evys, &[("model", &self.status.model)]));
        Some(said.join(" "))
    }
}

impl Render for ModelSection {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = &self.settings.theme;
        let texts = &self.settings.tools_panel.model;
        let status = &self.status;
        let names = [
            ("model", status.model.as_str()),
            ("address", &status.endpoint),
        ];
        let others = self.others();
        let muted = t.palette.muted_foreground;
        v_flex()
            .id("model-section")
            .test_support()
            .px(t.spacing.xl)
            .py(t.spacing.lg)
            .gap(t.spacing.xs)
            .line_height(t.line_heights.small)
            .border_b(t.border_width)
            .border_color(t.palette.border)
            .child(
                line("model-title", &texts.title, t.palette.foreground)
                    .text_size(t.text.normal)
                    .font_weight(FontWeight::MEDIUM),
            )
            .child(line("model-evys", &fill(&texts.evys, &names), muted))
            .when_some(others, |el, others| {
                let button = Button::new("use-evys-model")
                    .small()
                    .label(texts.use_evys.as_str())
                    .disabled(self.agents.no_change.is_some())
                    .on_click(
                        cx.listener(|this, _, _, _| this.commands.tell(Command::UseEvysModel)),
                    );
                let why = self.agents.no_change.as_deref();
                el.child(line(
                    "model-agents",
                    &others,
                    t.palette.secondary_foreground,
                ))
                .children(why.map(|why| line("model-no-change", why, muted)))
                .child(button)
            })
            .children(
                (self.agents.failed.as_deref())
                    .map(|failed| line("model-failed", failed, t.palette.red)),
            )
    }
}
