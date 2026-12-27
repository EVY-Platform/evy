//! Which source answers each use of a model, in the Tools panel: the chat, the permissions and the
//! steering, each from the local model or from Claude. Nothing is drawn when there is no choice.

use evy_contracts::answers::{Choice, Layer, Source};
use evy_contracts::fill;
use evy_host::api::model::Sources;
use evy_host::api::{Command, Commands, HostSnapshot};
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Window, div,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{Sizable as _, h_flex, radio::Radio, v_flex};

use crate::panel::line;
use crate::settings::{AnswersTexts, DesktopSettings, current};

#[derive(Debug)]
pub(crate) struct AnswersSection {
    settings: &'static DesktopSettings,
    commands: Commands,
    sources: Sources,
}

impl AnswersSection {
    pub(crate) fn new(commands: Commands, snapshot: &HostSnapshot, cx: &Context<Self>) -> Self {
        AnswersSection {
            settings: current(cx),
            commands,
            sources: snapshot.sources.clone(),
        }
    }

    pub(crate) fn set_snapshot(&mut self, snapshot: &HostSnapshot, cx: &mut Context<Self>) {
        if self.sources != snapshot.sources {
            self.sources = snapshot.sources.clone();
            cx.notify();
        }
    }

    fn texts(&self) -> &'static AnswersTexts {
        &self.settings.tools_panel.answers
    }

    /// The source shown for `layer`: the one in use, or the one that is looked at.
    fn shown(&self, layer: Layer, choice: Choice) -> Source {
        let change = self.sources.change.as_ref();
        change
            .filter(|change| change.layer == layer && change.failed.is_none())
            .map_or(choice.source, |change| change.source)
    }

    fn render_use(&self, layer: Layer, choice: Choice, cx: &Context<Self>) -> AnyElement {
        let t = &self.settings.theme;
        let texts = self.texts();
        let of = &texts.uses[&layer];
        let id = |what: &str| SharedString::from(format!("answers-{}-{what}", layer.as_str()));
        let muted = t.palette.muted_foreground;
        let shown = self.shown(layer, choice);
        let locked = choice.set_by.is_some() || self.sources.no_change.is_some();
        let sources = Source::ALL.into_iter().map(|source| {
            Radio::new(id(source.as_str()))
                .small()
                .label(texts.sources[&source].as_str())
                .checked(source == shown)
                .disabled(locked)
                .on_click(cx.listener(move |this, _, _, _| {
                    this.commands.tell(Command::ChooseSource { layer, source });
                }))
        });
        let row = h_flex()
            .justify_between()
            .gap(t.spacing.md)
            .child(line(id("name"), &of.name, t.palette.foreground))
            .child(h_flex().gap(t.spacing.lg).children(sources));
        let set_by = choice.set_by.map(|variable| {
            let said = fill(&texts.set_by, &[("variable", variable)]);
            line(id("set-by"), &said, t.palette.secondary_foreground)
        });
        v_flex()
            .pt(t.spacing.xs)
            .child(row)
            .child(line(id("gets"), &of.gets, muted))
            .children(set_by)
            .children(self.render_change(layer))
            .into_any_element()
    }

    /// What became of the last change of `layer`.
    fn render_change(&self, layer: Layer) -> Option<AnyElement> {
        let palette = &self.settings.theme.palette;
        let texts = self.texts();
        let change = self.sources.change.as_ref()?;
        if change.layer != layer {
            return None;
        }
        let source = ("source", texts.sources[&change.source].as_str());
        let shown = match &change.failed {
            None => {
                let said = match &change.step {
                    Some(step) => fill(&texts.step, &[source, ("step", step)]),
                    None => fill(&texts.checking, &[source]),
                };
                line("answers-checking", &said, palette.yellow)
            }
            Some(reason) => {
                let said = fill(&texts.failed, &[source, ("reason", reason)]);
                line("answers-failed", &said, palette.red)
            }
        };
        Some(shown.into_any_element())
    }
}

impl Render for AnswersSection {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sources = &self.sources;
        if sources.choices.is_empty() {
            return div().into_any_element();
        }
        let t = &self.settings.theme;
        let texts = self.texts();
        let muted = t.palette.muted_foreground;
        let about = fill(&texts.about, &[("model", &sources.claude_model)]);
        let uses = (sources.choices.iter()).map(|(layer, choice)| (*layer, *choice));
        let busy = sources.change.as_ref().is_some_and(|c| c.failed.is_none());
        let why = sources.no_change.as_deref().filter(|_| !busy);
        v_flex()
            .id("answers-section")
            .test_support()
            .px(t.spacing.xl)
            .py(t.spacing.lg)
            .gap(t.spacing.xs)
            .line_height(t.line_heights.small)
            .border_b(t.border_width)
            .border_color(t.palette.border)
            .child(
                line("answers-title", &texts.title, t.palette.foreground)
                    .text_size(t.text.normal)
                    .font_weight(FontWeight::MEDIUM),
            )
            .child(line("answers-about", &about, muted))
            .children(why.map(|why| line("answers-no-change", why, muted)))
            .children(uses.map(|(layer, choice)| self.render_use(layer, choice, cx)))
            .into_any_element()
    }
}
